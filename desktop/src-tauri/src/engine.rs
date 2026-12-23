//! Pure Rust backend engine for Stubhead Desktop.
//!
//! Kept strictly decoupled from Tauri window/runtime handles so every command
//! can be unit-tested headlessly via `cargo test` with no display server.

use std::path::{Path, PathBuf};
use std::time::Instant;

use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use stubhead_core::{
    ColumnValues, Dataset, FileAccess, MissingRules, OutputItem, Session, Value, VarType,
};
use stubhead_licence::{BUY_URL, Licence, LicenceError, PREFIX, PUBLIC_KEY_B64};
use stubhead_output::{
    DocItem, Document, chart_to_html, document_to_html, html_escape, items_to_csv, items_to_html,
    read_spv_file, table_to_html, write_pdf_file, write_spv_file, write_xlsx_file,
};

/// Embedded 500-case demo survey dataset (`site/demo/demo.sav`).
pub const DEMO_SAV_BYTES: &[u8] = include_bytes!("../../../site/demo/demo.sav");
pub const DEMO_FILE_NAME: &str = "demo.sav";
const PREVIEW_ROW_LIMIT: usize = 200;

/// Structured error returned by desktop commands and serialized over Tauri IPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl EngineError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn licence_required(message: impl Into<String>) -> Self {
        Self::new(402, "LICENCE_REQUIRED", message)
    }

    pub fn forbidden_command(verb: &str, detail: impl Into<String>) -> Self {
        Self::new(
            403,
            "FORBIDDEN_COMMAND",
            format!("Command {verb} is blocked: {}", detail.into()),
        )
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(404, "IO_ERROR", message)
    }

    pub fn syntax(message: impl Into<String>) -> Self {
        Self::new(400, "SYNTAX_ERROR", message)
    }

    pub fn invalid_format(message: impl Into<String>) -> Self {
        Self::new(400, "INVALID_FORMAT", message)
    }

    pub fn licence_error(message: impl Into<String>) -> Self {
        Self::new(400, "LICENCE_ERROR", message)
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{} {}] {}", self.status, self.code, self.message)
    }
}

impl std::error::Error for EngineError {}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValueLabelEntry {
    pub value: serde_json::Value,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VariableInfo {
    pub index: usize,
    pub name: String,
    pub var_type: String,
    pub width: Option<u32>,
    pub label: String,
    pub format: String,
    pub write_format: String,
    pub measure: String,
    pub missing: String,
    pub value_labels_count: usize,
    pub value_labels: Vec<ValueLabelEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DatasetInspection {
    pub source_path: Option<String>,
    pub file_name: String,
    pub is_demo: bool,
    pub file_label: String,
    pub encoding: String,
    pub weight: Option<String>,
    pub n_cases: usize,
    pub n_vars: usize,
    pub summary: String,
    pub variables: Vec<VariableInfo>,
    pub preview_columns: Vec<String>,
    pub preview_rows: Vec<Vec<serde_json::Value>>,
    pub documents: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: String,
    pub message: String,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunResult {
    pub html: String,
    pub standalone_html: String,
    pub csv: String,
    pub tables_count: usize,
    pub charts_count: usize,
    pub text_items_count: usize,
    pub diagnostics: Vec<Diagnostic>,
    pub elapsed_ms: u64,
    pub licensed: bool,
    pub is_demo: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportResult {
    pub format: String,
    pub out_path: String,
    pub bytes_written: usize,
    pub tables_count: usize,
    pub charts_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LicenceStatus {
    pub licensed: bool,
    pub status: String,
    pub source: Option<String>,
    pub path: String,
    pub tier: Option<String>,
    pub email: Option<String>,
    pub seats: Option<u32>,
    pub expiry: Option<String>,
    pub order: Option<String>,
    pub error: Option<String>,
    pub buy_url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpvTableSummary {
    pub index: usize,
    pub title: String,
    pub rows: usize,
    pub columns: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpvChartSummary {
    pub index: usize,
    pub title: String,
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpvInspection {
    pub path: String,
    pub file_name: String,
    pub html: String,
    pub standalone_html: String,
    pub csv: String,
    pub headings: Vec<String>,
    pub tables: Vec<SpvTableSummary>,
    pub charts: Vec<SpvChartSummary>,
    pub tables_count: usize,
    pub charts_count: usize,
}

/// Internal context used so production code uses the real compiled-in Ed25519
/// public key and CLI licence path while tests can supply an isolated temp path
/// and synthetic signing keypair without mutating process env vars.
#[derive(Clone, Debug)]
pub(crate) struct LicenceContext {
    pub path: PathBuf,
    pub env_key: Option<String>,
    pub verifying_key: [u8; 32],
    pub now_unix: i64,
}

impl LicenceContext {
    pub fn production() -> Self {
        let env_key = std::env::var("STUBHEAD_LICENCE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Self {
            path: resolve_cli_licence_path(),
            env_key,
            verifying_key: production_public_key_bytes(),
            now_unix: stubhead_licence::now_unix(),
        }
    }
}

/// Returns the exact licence file path used by the `stubhead` CLI
/// (`crates/licence/src/lib.rs`: `$XDG_CONFIG_HOME/stubhead/licence` or
/// `$HOME/.config/stubhead/licence`, with a Windows `USERPROFILE`/`APPDATA`
/// fallback when neither `XDG_CONFIG_HOME` nor `HOME` is set).
pub fn resolve_cli_licence_path() -> PathBuf {
    if std::env::var_os("XDG_CONFIG_HOME").is_some() || std::env::var_os("HOME").is_some() {
        return stubhead_licence::licence_path();
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        return PathBuf::from(profile)
            .join(".config")
            .join("stubhead")
            .join("licence");
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("stubhead").join("licence");
    }
    stubhead_licence::licence_path()
}

fn legacy_licence_key_path(primary: &Path) -> PathBuf {
    primary.with_file_name("licence.key")
}

fn production_public_key_bytes() -> [u8; 32] {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(PUBLIC_KEY_B64)
        .expect("compiled-in Stubhead licence public key must decode");
    raw.as_slice()
        .try_into()
        .expect("compiled-in Stubhead licence public key must be 32 bytes")
}

/// Verify an `SBH1.<payload>.<signature>` key against a 32-byte Ed25519
/// verifying key at `now_unix`. For production keys this matches
/// `stubhead_licence::verify_at` byte-for-byte.
pub(crate) fn verify_sbh1_with_key(
    key: &str,
    pubkey_bytes: &[u8; 32],
    now: i64,
) -> Result<Licence, LicenceError> {
    if pubkey_bytes == &production_public_key_bytes() {
        return stubhead_licence::verify_at(key, now);
    }
    let key = key.trim();
    let mut parts = key.split('.');
    if parts.next() != Some(PREFIX) {
        return Err(LicenceError::Prefix);
    }
    let payload_b64 = parts.next().ok_or(LicenceError::Malformed)?;
    let sig_b64 = parts.next().ok_or(LicenceError::Malformed)?;
    if parts.next().is_some() {
        return Err(LicenceError::Malformed);
    }
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let payload = engine
        .decode(payload_b64)
        .map_err(|_| LicenceError::Malformed)?;
    let sig_bytes = engine
        .decode(sig_b64)
        .map_err(|_| LicenceError::Malformed)?;
    let sig_arr: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(|_| LicenceError::Malformed)?;
    let verifying_key =
        VerifyingKey::from_bytes(pubkey_bytes).map_err(|_| LicenceError::Signature)?;
    let signature = Signature::from_bytes(&sig_arr);
    verifying_key
        .verify(&payload, &signature)
        .map_err(|_| LicenceError::Signature)?;
    let licence: Licence =
        serde_json::from_slice(&payload).map_err(|e| LicenceError::Json(e.to_string()))?;
    licence.is_valid_at(now)?;
    Ok(licence)
}

fn read_stored_key(path: &Path) -> Option<String> {
    if let Ok(raw) = std::fs::read_to_string(path)
        && !raw.trim().is_empty()
    {
        return Some(raw);
    }
    let legacy = legacy_licence_key_path(path);
    if legacy != path
        && let Ok(raw) = std::fs::read_to_string(&legacy)
        && !raw.trim().is_empty()
    {
        return Some(raw);
    }
    None
}

pub fn licence_status() -> LicenceStatus {
    licence_status_with_context(&LicenceContext::production())
}

pub(crate) fn licence_status_with_context(ctx: &LicenceContext) -> LicenceStatus {
    let path_str = ctx.path.display().to_string();
    let (raw_opt, source) = if let Some(ref env_val) = ctx.env_key {
        (Some(env_val.clone()), Some("env".to_string()))
    } else if let Some(file_val) = read_stored_key(&ctx.path) {
        (Some(file_val), Some("file".to_string()))
    } else {
        (None, None)
    };

    let Some(raw) = raw_opt else {
        return LicenceStatus {
            licensed: false,
            status: "unlicensed".to_string(),
            source: None,
            path: path_str,
            tier: None,
            email: None,
            seats: None,
            expiry: None,
            order: None,
            error: None,
            buy_url: BUY_URL.to_string(),
        };
    };

    match verify_sbh1_with_key(&raw, &ctx.verifying_key, ctx.now_unix) {
        Ok(lic) => LicenceStatus {
            licensed: true,
            status: "active".to_string(),
            source,
            path: path_str,
            tier: Some(lic.tier.as_str().to_string()),
            email: Some(lic.email.clone()),
            seats: Some(lic.seats),
            expiry: Some(lic.expiry_date()),
            order: (!lic.order.is_empty()).then_some(lic.order),
            error: None,
            buy_url: BUY_URL.to_string(),
        },
        Err(err) => {
            let status = match err {
                LicenceError::Expired(_) => "expired",
                _ => "invalid",
            };
            LicenceStatus {
                licensed: false,
                status: status.to_string(),
                source,
                path: path_str,
                tier: None,
                email: None,
                seats: None,
                expiry: None,
                order: None,
                error: Some(err.to_string()),
                buy_url: BUY_URL.to_string(),
            }
        }
    }
}

pub fn activate_licence(key: &str) -> Result<LicenceStatus, EngineError> {
    activate_licence_with_context(key, &LicenceContext::production())
}

pub(crate) fn activate_licence_with_context(
    key: &str,
    ctx: &LicenceContext,
) -> Result<LicenceStatus, EngineError> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(EngineError::licence_error("licence key is empty"));
    }
    let _licence = verify_sbh1_with_key(trimmed, &ctx.verifying_key, ctx.now_unix)
        .map_err(|e| EngineError::licence_error(e.to_string()))?;
    if let Some(parent) = ctx.path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| EngineError::io(format!("creating {}: {e}", parent.display())))?;
    }
    std::fs::write(&ctx.path, trimmed)
        .map_err(|e| EngineError::io(format!("writing {}: {e}", ctx.path.display())))?;
    let mut refreshed = ctx.clone();
    refreshed.env_key = None;
    Ok(licence_status_with_context(&refreshed))
}

pub fn clear_licence() -> Result<LicenceStatus, EngineError> {
    clear_licence_with_context(&LicenceContext::production())
}

pub(crate) fn clear_licence_with_context(
    ctx: &LicenceContext,
) -> Result<LicenceStatus, EngineError> {
    for candidate in [ctx.path.clone(), legacy_licence_key_path(&ctx.path)] {
        if candidate.exists() {
            std::fs::remove_file(&candidate)
                .map_err(|e| EngineError::io(format!("removing {}: {e}", candidate.display())))?;
        }
    }
    Ok(licence_status_with_context(ctx))
}

/// Inspect the embedded 500-case demo dataset.
pub fn inspect_demo_dataset() -> Result<DatasetInspection, EngineError> {
    let ds = stubhead_sav::read_bytes(DEMO_SAV_BYTES)
        .map_err(|e| EngineError::io(format!("reading built-in demo dataset: {e}")))?;
    Ok(build_dataset_inspection(&ds, None, DEMO_FILE_NAME, true))
}

/// Load a `.sav`, `.zsav`, or `.por` dataset from disk and return its
/// metadata, variable dictionary, preview rows, and summary.
pub fn inspect_dataset(path: &Path) -> Result<DatasetInspection, EngineError> {
    let ds = stubhead_sav::read_path(path)
        .map_err(|e| EngineError::io(format!("reading {}: {e}", path.display())))?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("dataset.sav")
        .to_string();
    Ok(build_dataset_inspection(
        &ds,
        Some(path.display().to_string()),
        &file_name,
        false,
    ))
}

fn build_dataset_inspection(
    ds: &Dataset,
    source_path: Option<String>,
    file_name: &str,
    is_demo: bool,
) -> DatasetInspection {
    let n_cases = ds.n_cases();
    let n_vars = ds.dict.vars.len();
    let weight = ds.dict.weight.map(|i| ds.dict.vars[i].name.clone());

    let mut variables = Vec::with_capacity(n_vars);
    let mut preview_columns = Vec::with_capacity(n_vars);

    for (idx, v) in ds.dict.vars.iter().enumerate() {
        preview_columns.push(v.name.clone());
        let (var_type, width) = match v.var_type {
            VarType::Numeric => ("numeric".to_string(), None),
            VarType::String(w) => ("string".to_string(), Some(w)),
        };
        let missing = match &v.missing {
            MissingRules::None => String::new(),
            MissingRules::One(a) => format!("{a}"),
            MissingRules::Discrete(vals) => vals
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            MissingRules::Range(lo, hi) => format!("{lo} THRU {hi}"),
            MissingRules::RangePlus { lo, hi, discrete } => {
                format!("{lo} THRU {hi}, {discrete}")
            }
            MissingRules::Strings(list) => list.join(", "),
        };
        let value_labels: Vec<ValueLabelEntry> = match &v.value_labels {
            None => Vec::new(),
            Some(vl) => vl
                .labels
                .iter()
                .map(|(val, label)| ValueLabelEntry {
                    value: match val {
                        Value::Num(n) => serde_json::json!(n),
                        Value::Str(s) => serde_json::json!(s),
                    },
                    label: label.clone(),
                })
                .collect(),
        };
        variables.push(VariableInfo {
            index: idx,
            name: v.name.clone(),
            var_type,
            width,
            label: v.label.clone(),
            format: v.print_format.to_spec_string(),
            write_format: v.write_format.to_spec_string(),
            measure: format!("{:?}", v.measure).to_lowercase(),
            missing,
            value_labels_count: value_labels.len(),
            value_labels,
        });
    }

    let preview_count = n_cases.min(PREVIEW_ROW_LIMIT);
    let mut preview_rows = Vec::with_capacity(preview_count);
    for row_idx in 0..preview_count {
        let mut row = Vec::with_capacity(n_vars);
        for col in ds.columns.iter().take(n_vars) {
            let cell = match &col.values {
                ColumnValues::Num(vals) => {
                    let x = vals.get(row_idx).copied().unwrap_or(f64::NAN);
                    if x.is_nan() {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!(x)
                    }
                }
                ColumnValues::Str(vals) => match vals.get(row_idx).and_then(|s| s.as_ref()) {
                    Some(s) => serde_json::Value::String(s.clone()),
                    None => serde_json::Value::Null,
                },
            };
            row.push(cell);
        }
        preview_rows.push(row);
    }

    let encoding = if ds.dict.encoding.is_empty() {
        "UTF-8".to_string()
    } else {
        ds.dict.encoding.clone()
    };
    let summary = format!(
        "{file_name} — {n_cases} cases · {n_vars} variables · {encoding}{}",
        if is_demo { " (built-in demo)" } else { "" }
    );

    DatasetInspection {
        source_path,
        file_name: file_name.to_string(),
        is_demo,
        file_label: ds.dict.file_label.clone(),
        encoding,
        weight,
        n_cases,
        n_vars,
        summary,
        variables,
        preview_columns,
        preview_rows,
        documents: ds.dict.documents.clone(),
    }
}

/// Detect unconditionally blocked verbs (`HOST`, `INCLUDE`, `INSERT`) and,
/// when unlicensed, external file I/O verbs (`GET`, `IMPORT`, `SAVE`, `XSAVE`,
/// `EXPORT`, `XEXPORT`, `FILE HANDLE`, `ADD FILES`, `MATCH FILES`).
fn check_forbidden_syntax(syntax: &str, licensed: bool) -> Result<(), EngineError> {
    // 1. Parse command heads cleanly with the real SPSS tokenizer when possible.
    if let Ok(lexed) = stubhead_syntax::tokenizer::lex(syntax) {
        let commands = stubhead_syntax::split_commands(lexed.tokens);
        for cmd in &commands {
            let head = cmd.name.as_str();
            if matches!(head, "HOST" | "INCLUDE" | "INSERT") {
                return Err(EngineError::forbidden_command(
                    head,
                    "shell execution and external script inclusion are disabled in Stubhead Desktop",
                ));
            }
            if !licensed
                && matches!(
                    head,
                    "GET" | "IMPORT" | "SAVE" | "XSAVE" | "EXPORT" | "XEXPORT" | "FILE"
                )
            {
                return Err(EngineError::licence_required(format!(
                    "{head} on external files requires a valid Stubhead licence. Activate a key or use the 500-case demo dataset."
                )));
            }
            if !licensed && matches!(head, "ADD" | "MATCH") {
                let second = cmd
                    .tokens
                    .first()
                    .and_then(|t| t.word())
                    .map(str::to_ascii_uppercase);
                if second.as_deref() == Some("FILES") {
                    return Err(EngineError::licence_required(format!(
                        "{head} FILES requires a valid Stubhead licence."
                    )));
                }
            }
        }
    }

    // 2. Belt-and-suspenders scan on non-comment lines so macros (`DEFINE`) or
    //    malformed syntax can never smuggle `HOST`, `INCLUDE`, or `INSERT`.
    for raw_line in syntax.lines() {
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with('*') || trimmed.starts_with("/*") {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        for word in upper.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '@') {
            if matches!(word, "HOST" | "INCLUDE" | "INSERT") {
                return Err(EngineError::forbidden_command(
                    word,
                    "shell execution and external script inclusion are disabled in Stubhead Desktop",
                ));
            }
        }
    }

    Ok(())
}

/// Why unlicensed syntax may not open files (shown after the refused path).
const UNLICENSED_FILES: &str = "syntax that reads or writes files requires a valid Stubhead licence. Activate a key or use the 500-case demo dataset";

struct ExecutionBundle {
    session: Session,
    doc: Document,
    elapsed_ms: u64,
    licensed: bool,
    is_demo: bool,
}

fn execute_syntax_internal(
    dataset_path_opt: Option<&Path>,
    syntax: &str,
    allow_demo: bool,
    ctx: &LicenceContext,
) -> Result<ExecutionBundle, EngineError> {
    if syntax.trim().is_empty() {
        return Err(EngineError::syntax("syntax is empty"));
    }

    let status = licence_status_with_context(ctx);
    let licensed = status.licensed;
    let is_demo = dataset_path_opt.is_none();

    if let Some(path) = dataset_path_opt {
        if !licensed {
            let reason = status
                .error
                .unwrap_or_else(|| "no valid SBH1 licence key installed".to_string());
            return Err(EngineError::licence_required(format!(
                "Running syntax on external dataset '{}' requires a valid non-expired SBH1 licence ({reason}). Load the 500-case demo or activate a key at {BUY_URL}.",
                path.display()
            )));
        }
    } else if !allow_demo && !licensed {
        return Err(EngineError::licence_required(format!(
            "A valid non-expired SBH1 licence is required when demo mode is disabled. Activate a key at {BUY_URL}."
        )));
    }

    check_forbidden_syntax(syntax, licensed)?;

    let dataset = match dataset_path_opt {
        Some(path) => stubhead_sav::read_path(path)
            .map_err(|e| EngineError::io(format!("reading {}: {e}", path.display())))?,
        None => stubhead_sav::read_bytes(DEMO_SAV_BYTES)
            .map_err(|e| EngineError::io(format!("reading built-in demo dataset: {e}")))?,
    };

    let start = Instant::now();
    let mut session = Session::new(dataset);
    if !licensed {
        // The verb check above gives the common refusals; the engine policy
        // catches every other command that opens a file (MSAVE, SYSFILE INFO,
        // APPLY DICTIONARY, DATA LIST FILE=, ...).
        session.file_access = FileAccess::denied(UNLICENSED_FILES);
    }
    stubhead_syntax::run(&mut session, syntax).map_err(|e| {
        let message = e.to_string();
        if !licensed && message.contains(UNLICENSED_FILES) {
            EngineError::licence_required(message)
        } else {
            EngineError::syntax(message)
        }
    })?;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let doc = Document::from_output_items(&session.output);

    Ok(ExecutionBundle {
        session,
        doc,
        elapsed_ms,
        licensed,
        is_demo,
    })
}

fn extract_diagnostics(session: &Session) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for line in &session.log {
        let lower = line.to_ascii_lowercase();
        let severity = if lower.contains("error:") {
            "error"
        } else if lower.contains("warning:") {
            "warning"
        } else {
            "info"
        };
        diagnostics.push(Diagnostic {
            severity: severity.to_string(),
            message: line.clone(),
            line: None,
        });
    }
    for item in &session.output {
        if let OutputItem::Text(text) = item {
            let lower = text.to_ascii_lowercase();
            if lower.contains("warning:") || lower.contains("error:") {
                let severity = if lower.contains("error:") {
                    "error"
                } else {
                    "warning"
                };
                diagnostics.push(Diagnostic {
                    severity: severity.to_string(),
                    message: text.clone(),
                    line: None,
                });
            }
        }
    }
    diagnostics
}

fn count_output_items(items: &[OutputItem]) -> (usize, usize, usize) {
    let mut tables = 0;
    let mut charts = 0;
    let mut texts = 0;
    for item in items {
        match item {
            OutputItem::Table(_) => tables += 1,
            OutputItem::Chart(_) => charts += 1,
            OutputItem::Text(_) => texts += 1,
            OutputItem::PageBreak => {}
        }
    }
    (tables, charts, texts)
}

/// Run SPSS syntax against either the embedded 500-case demo dataset
/// (`dataset_path_opt == None`, `allow_demo == true`) or a local dataset file
/// (requires a valid non-expired offline `SBH1` licence).
pub fn run_syntax(
    dataset_path_opt: Option<&Path>,
    syntax: &str,
    allow_demo: bool,
) -> Result<RunResult, EngineError> {
    run_syntax_with_context(dataset_path_opt, syntax, allow_demo, &LicenceContext::production())
}

pub(crate) fn run_syntax_with_context(
    dataset_path_opt: Option<&Path>,
    syntax: &str,
    allow_demo: bool,
    ctx: &LicenceContext,
) -> Result<RunResult, EngineError> {
    let bundle = execute_syntax_internal(dataset_path_opt, syntax, allow_demo, ctx)?;
    let (tables_count, charts_count, text_items_count) = count_output_items(&bundle.session.output);
    let html = items_to_html(&bundle.session.output);
    let standalone_html = document_to_html(&bundle.doc);
    let csv = items_to_csv(&bundle.session.output);
    let diagnostics = extract_diagnostics(&bundle.session);

    Ok(RunResult {
        html,
        standalone_html,
        csv,
        tables_count,
        charts_count,
        text_items_count,
        diagnostics,
        elapsed_ms: bundle.elapsed_ms,
        licensed: bundle.licensed,
        is_demo: bundle.is_demo,
    })
}

/// Execute syntax and write the output in the requested format (`spv`, `xlsx`,
/// `pdf`, `html`, or `csv`) to `out_path`.
pub fn export_output(
    dataset_path_opt: Option<&Path>,
    syntax: &str,
    format: &str,
    out_path: &Path,
) -> Result<ExportResult, EngineError> {
    export_output_with_context(
        dataset_path_opt,
        syntax,
        format,
        out_path,
        &LicenceContext::production(),
    )
}

pub(crate) fn export_output_with_context(
    dataset_path_opt: Option<&Path>,
    syntax: &str,
    format: &str,
    out_path: &Path,
    ctx: &LicenceContext,
) -> Result<ExportResult, EngineError> {
    let fmt = format.trim().trim_start_matches('.').to_ascii_lowercase();
    if !matches!(fmt.as_str(), "spv" | "xlsx" | "pdf" | "html" | "csv") {
        return Err(EngineError::invalid_format(format!(
            "unsupported export format '{format}'; expected spv, xlsx, pdf, html, or csv"
        )));
    }

    let bundle = execute_syntax_internal(dataset_path_opt, syntax, true, ctx)?;
    let (tables_count, charts_count, _) = count_output_items(&bundle.session.output);

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| EngineError::io(format!("creating {}: {e}", parent.display())))?;
    }

    match fmt.as_str() {
        "spv" => write_spv_file(out_path, &bundle.doc)
            .map_err(|e| EngineError::io(format!("writing SPV {}: {e}", out_path.display())))?,
        "xlsx" => write_xlsx_file(out_path, &bundle.doc)
            .map_err(|e| EngineError::io(format!("writing XLSX {}: {e}", out_path.display())))?,
        "pdf" => write_pdf_file(out_path, &bundle.doc)
            .map_err(|e| EngineError::io(format!("writing PDF {}: {e}", out_path.display())))?,
        "html" => {
            let html = document_to_html(&bundle.doc);
            std::fs::write(out_path, html.as_bytes())
                .map_err(|e| EngineError::io(format!("writing HTML {}: {e}", out_path.display())))?;
        }
        "csv" => {
            let csv = items_to_csv(&bundle.session.output);
            std::fs::write(out_path, csv.as_bytes())
                .map_err(|e| EngineError::io(format!("writing CSV {}: {e}", out_path.display())))?;
        }
        _ => unreachable!(),
    }

    let bytes_written = std::fs::metadata(out_path)
        .map(|m| m.len() as usize)
        .unwrap_or(0);

    Ok(ExportResult {
        format: fmt,
        out_path: out_path.display().to_string(),
        bytes_written,
        tables_count,
        charts_count,
    })
}

fn render_doc_fragment(doc: &Document) -> String {
    let mut out = String::new();
    for item in &doc.items {
        match item {
            DocItem::Heading(h) => {
                let lvl = h.level.clamp(1, 4) + 1;
                out.push_str(&format!("<h{lvl} class=\"sh-heading\">"));
                out.push_str(&html_escape(&h.label));
                out.push_str(&format!("</h{lvl}>\n"));
            }
            DocItem::Text(text) => {
                out.push_str("<pre class=\"sh-log\">");
                out.push_str(&html_escape(text));
                out.push_str("</pre>\n");
            }
            DocItem::Table(table) => out.push_str(&table_to_html(table)),
            DocItem::Chart(chart) => out.push_str(&chart_to_html(chart)),
            DocItem::PageBreak => out.push_str("<div class=\"sh-page-break\"></div>\n"),
        }
    }
    out
}

/// Read an SPSS Viewer `.spv` archive and return an HTML preview, CSV export,
/// and structured lists of headings, tables, and charts.
pub fn inspect_spv(path: &Path) -> Result<SpvInspection, EngineError> {
    let doc = read_spv_file(path)
        .map_err(|e| EngineError::io(format!("reading SPV {}: {e}", path.display())))?;
    let mut headings = Vec::new();
    let mut tables = Vec::new();
    let mut charts = Vec::new();

    for item in &doc.items {
        match item {
            DocItem::Heading(h) => headings.push(h.label.clone()),
            DocItem::Table(t) => tables.push(SpvTableSummary {
                index: tables.len(),
                title: t.title.clone(),
                rows: t.rows.len(),
                columns: t.column_titles.len(),
            }),
            DocItem::Chart(c) => charts.push(SpvChartSummary {
                index: charts.len(),
                title: c.title.clone(),
                kind: format!("{:?}", c.kind).to_lowercase(),
            }),
            DocItem::Text(_) | DocItem::PageBreak => {}
        }
    }

    let html = render_doc_fragment(&doc);
    let standalone_html = document_to_html(&doc);
    let csv = items_to_csv(&doc.to_output_items());
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.spv")
        .to_string();

    Ok(SpvInspection {
        path: path.display().to_string(),
        file_name,
        html,
        standalone_html,
        csv,
        headings,
        tables_count: tables.len(),
        charts_count: charts.len(),
        tables,
        charts,
    })
}

/// Direct engine capability metadata referencing the statistics and CTABLES
/// engines compiled into the desktop binary.
pub fn engine_info() -> serde_json::Value {
    let ctables_ready = stubhead_syntax::tokenizer::lex("/TABLE a [C].")
        .ok()
        .and_then(|lexed| {
            let cmds = stubhead_syntax::split_commands(lexed.tokens);
            cmds.first()
                .map(|c| stubhead_ctables::parser::parse(&c.tokens).is_ok())
        })
        .unwrap_or(false);
    let stats_ready = {
        let mut s = Session::new(Dataset::default());
        stubhead_stats::dispatch(
            &mut s,
            &stubhead_core::Command {
                name: "NOOP".to_string(),
                tokens: Vec::new(),
                line: 1,
            },
        )
        .is_err()
    };
    serde_json::json!({
        "name": "Stubhead Desktop",
        "version": env!("CARGO_PKG_VERSION"),
        "licence_path": resolve_cli_licence_path().display().to_string(),
        "ctables_ready": ctables_ready,
        "stats_ready": stats_ready,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use stubhead_licence::Tier;

    static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "stubhead-desktop-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn make_test_keypair() -> (SigningKey, [u8; 32]) {
        let secret = [7u8; 32];
        let signing = SigningKey::from_bytes(&secret);
        let pubkey = signing.verifying_key().to_bytes();
        (signing, pubkey)
    }

    fn sign_sbh1(signing: &SigningKey, tier: Tier, email: &str, exp: i64) -> String {
        let payload = serde_json::to_vec(&Licence {
            v: 1,
            product: "stubhead".to_string(),
            tier,
            email: email.to_string(),
            seats: 1,
            iat: 1_700_000_000,
            exp,
            order: "ord_test_001".to_string(),
        })
        .expect("serialize licence");
        let sig = signing.sign(&payload);
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        format!(
            "{PREFIX}.{}.{}",
            b64.encode(&payload),
            b64.encode(sig.to_bytes())
        )
    }

    fn make_ctx(dir: &TestDir, pubkey: [u8; 32], now: i64) -> LicenceContext {
        LicenceContext {
            path: dir.path.join("stubhead").join("licence"),
            env_key: None,
            verifying_key: pubkey,
            now_unix: now,
        }
    }

    #[test]
    fn inspect_demo_and_disk_sav_dataset() {
        let demo = inspect_demo_dataset().expect("inspect embedded demo");
        assert!(demo.is_demo);
        assert_eq!(demo.n_cases, 500);
        assert_eq!(demo.n_vars, 5);
        assert_eq!(demo.preview_rows.len(), PREVIEW_ROW_LIMIT);
        let names: Vec<&str> = demo.variables.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, vec!["region", "age", "income", "satisfaction", "weight"]);

        // Write a real .sav to disk and inspect via inspect_dataset(path)
        let dir = TestDir::new("inspect");
        let sav_path = dir.path.join("sample.sav");
        std::fs::write(&sav_path, DEMO_SAV_BYTES).expect("write sav");
        let disk = inspect_dataset(&sav_path).expect("inspect disk sav");
        assert!(!disk.is_demo);
        assert_eq!(disk.file_name, "sample.sav");
        assert_eq!(disk.n_cases, 500);
        assert_eq!(disk.n_vars, 5);
        assert_eq!(disk.preview_columns.len(), 5);
    }

    #[test]
    fn run_syntax_allows_unlicensed_demo_and_computes_tables_and_charts() {
        let dir = TestDir::new("demo-run");
        let (_, pubkey) = make_test_keypair();
        let ctx = make_ctx(&dir, pubkey, 1_750_000_000);

        let syntax = "\
            DESCRIPTIVES VARIABLES=age income satisfaction.\n\
            CTABLES /TABLE region [C] BY satisfaction [C][COUNT F40.0].\n\
            GRAPH /BAR(SIMPLE)=COUNT BY region.\n";
        let res = run_syntax_with_context(None, syntax, true, &ctx)
            .expect("demo syntax should succeed unlicensed");
        assert!(!res.licensed);
        assert!(res.is_demo);
        assert!(res.tables_count >= 2, "expected >= 2 tables, got {}", res.tables_count);
        assert!(res.charts_count >= 1, "expected >= 1 chart, got {}", res.charts_count);
        assert!(res.html.contains("<table class=\"sh-table\">"));
        assert!(res.html.contains("<svg"));
        assert!(res.csv.contains("Descriptive Statistics"));
    }

    #[test]
    fn run_syntax_blocks_external_sav_without_licence_with_402() {
        let dir = TestDir::new("unlicensed-402");
        let (_, pubkey) = make_test_keypair();
        let ctx = make_ctx(&dir, pubkey, 1_750_000_000);

        let sav_path = dir.path.join("client.sav");
        std::fs::write(&sav_path, DEMO_SAV_BYTES).expect("write sav");

        let err = run_syntax_with_context(
            Some(&sav_path),
            "DESCRIPTIVES VARIABLES=age income.",
            true,
            &ctx,
        )
        .expect_err("external .sav must fail without licence");
        assert_eq!(err.status, 402);
        assert_eq!(err.code, "LICENCE_REQUIRED");

        // Also block GET FILE bypass attempt in unlicensed demo mode.
        let bypass_err = run_syntax_with_context(
            None,
            &format!("GET FILE='{}'.\nDESCRIPTIVES ALL.", sav_path.display()),
            true,
            &ctx,
        )
        .expect_err("GET FILE must be rejected in unlicensed demo mode");
        assert_eq!(bypass_err.status, 402);
        assert_eq!(bypass_err.code, "LICENCE_REQUIRED");
    }

    #[test]
    fn unlicensed_demo_syntax_cannot_open_files_through_any_command() {
        let dir = TestDir::new("unlicensed-files");
        let (_, pubkey) = make_test_keypair();
        let ctx = make_ctx(&dir, pubkey, 1_750_000_000);
        let sav_path = dir.path.join("client.sav");
        std::fs::write(&sav_path, DEMO_SAV_BYTES).expect("write sav");
        let planted = dir.path.join("planted.sav");

        let msave = format!(
            "MATRIX.\nCOMPUTE X={{1,2;3,4}}.\nMSAVE X /TYPE=COV /OUTFILE='{}'.\nEND MATRIX.",
            planted.display()
        );
        let err = run_syntax_with_context(None, &msave, true, &ctx)
            .expect_err("MSAVE must be refused unlicensed");
        assert_eq!(err.status, 402);
        assert_eq!(err.code, "LICENCE_REQUIRED");
        assert!(!planted.exists());

        let info = format!("SYSFILE INFO '{}'.", sav_path.display());
        let err = run_syntax_with_context(None, &info, true, &ctx)
            .expect_err("SYSFILE INFO must be refused unlicensed");
        assert_eq!(err.status, 402);
        assert_eq!(err.code, "LICENCE_REQUIRED");
    }

    #[test]
    fn run_syntax_succeeds_with_signed_sbh1_key_and_rejects_expired() {
        let dir = TestDir::new("signed-sbh1");
        let (signing, pubkey) = make_test_keypair();
        let now = 1_750_000_000;
        let ctx = make_ctx(&dir, pubkey, now);

        let sav_path = dir.path.join("external.sav");
        std::fs::write(&sav_path, DEMO_SAV_BYTES).expect("write sav");

        // 1. Expired key is rejected on activation.
        let expired_key = sign_sbh1(&signing, Tier::Pro, "expired@example.com", now - 3600);
        let exp_err = activate_licence_with_context(&expired_key, &ctx)
            .expect_err("expired key must not activate");
        assert_eq!(exp_err.code, "LICENCE_ERROR");

        // 2. Valid non-expired signed key activates, persists, and unlocks external .sav.
        let valid_key = sign_sbh1(&signing, Tier::Pro, "analyst@example.com", now + 86_400 * 30);
        let activated = activate_licence_with_context(&valid_key, &ctx)
            .expect("valid SBH1 key must activate");
        assert!(activated.licensed);
        assert_eq!(activated.status, "active");
        assert_eq!(activated.tier.as_deref(), Some("pro"));
        assert_eq!(activated.email.as_deref(), Some("analyst@example.com"));
        assert!(ctx.path.exists());

        let res = run_syntax_with_context(
            Some(&sav_path),
            "DESCRIPTIVES VARIABLES=age income.",
            false,
            &ctx,
        )
        .expect("licensed external .sav must succeed");
        assert!(res.licensed);
        assert!(!res.is_demo);
        assert!(res.tables_count >= 1);
        assert!(res.csv.contains("income"));

        // 3. Clearing the licence reverts to unlicensed and blocks external .sav again.
        let cleared = clear_licence_with_context(&ctx).expect("clear licence");
        assert!(!cleared.licensed);
        assert_eq!(cleared.status, "unlicensed");
        assert!(!ctx.path.exists());

        let err_after_clear = run_syntax_with_context(
            Some(&sav_path),
            "DESCRIPTIVES VARIABLES=age.",
            true,
            &ctx,
        )
        .expect_err("external .sav must fail after clearing licence");
        assert_eq!(err_after_clear.status, 402);

        // 4. Env var STUBHEAD_LICENCE also unlocks without a file on disk.
        let mut env_ctx = ctx.clone();
        env_ctx.env_key = Some(valid_key);
        let env_status = licence_status_with_context(&env_ctx);
        assert!(env_status.licensed);
        assert_eq!(env_status.source.as_deref(), Some("env"));
        let env_res = run_syntax_with_context(
            Some(&sav_path),
            "FREQUENCIES VARIABLES=region.",
            false,
            &env_ctx,
        )
        .expect("env licence must unlock external .sav");
        assert!(env_res.licensed);
        assert!(env_res.tables_count >= 1);
    }

    #[test]
    fn blocks_host_include_and_insert_even_when_licensed() {
        let dir = TestDir::new("forbidden-verbs");
        let (signing, pubkey) = make_test_keypair();
        let now = 1_750_000_000;
        let mut ctx = make_ctx(&dir, pubkey, now);
        ctx.env_key = Some(sign_sbh1(&signing, Tier::Site, "sec@example.com", 0));

        for bad in [
            "HOST COMMAND=['whoami'].",
            "host command=['id'].",
            "INCLUDE FILE='other.sps'.",
            "INSERT FILE='other.sps'.",
            "DESCRIPTIVES VARIABLES=age.\nINCLUDE FILE='/etc/passwd'.",
        ] {
            let err = run_syntax_with_context(None, bad, true, &ctx)
                .expect_err(&format!("expected forbidden error for: {bad}"));
            assert_eq!(err.status, 403, "syntax={bad}");
            assert_eq!(err.code, "FORBIDDEN_COMMAND", "syntax={bad}");
        }
    }

    #[test]
    fn export_output_writes_csv_html_xlsx_spv_pdf_and_inspect_spv_reads_back() {
        let dir = TestDir::new("exports");
        let (_, pubkey) = make_test_keypair();
        let ctx = make_ctx(&dir, pubkey, 1_750_000_000);
        let syntax = "\
            DESCRIPTIVES VARIABLES=age income satisfaction.\n\
            GRAPH /BAR(SIMPLE)=COUNT BY region.\n";

        // CSV
        let csv_path = dir.path.join("report.csv");
        let csv_res = export_output_with_context(None, syntax, "csv", &csv_path, &ctx)
            .expect("export csv");
        assert!(csv_res.bytes_written > 20);
        let csv_text = std::fs::read_to_string(&csv_path).expect("read csv");
        assert!(csv_text.contains("Descriptive Statistics"));

        // HTML
        let html_path = dir.path.join("report.html");
        let html_res = export_output_with_context(None, syntax, "html", &html_path, &ctx)
            .expect("export html");
        assert!(html_res.bytes_written > 100);
        let html_text = std::fs::read_to_string(&html_path).expect("read html");
        assert!(html_text.contains("<table class=\"sh-table\">"));
        assert!(html_text.contains("<svg"));

        // XLSX (ZIP magic PK\x03\x04)
        let xlsx_path = dir.path.join("report.xlsx");
        let xlsx_res = export_output_with_context(None, syntax, "xlsx", &xlsx_path, &ctx)
            .expect("export xlsx");
        assert!(xlsx_res.bytes_written > 200);
        let xlsx_bytes = std::fs::read(&xlsx_path).expect("read xlsx");
        assert!(xlsx_bytes.starts_with(b"PK\x03\x04"));

        // PDF (%PDF-1.4 ... %%EOF)
        let pdf_path = dir.path.join("report.pdf");
        let pdf_res = export_output_with_context(None, syntax, "pdf", &pdf_path, &ctx)
            .expect("export pdf");
        assert!(pdf_res.bytes_written > 200);
        let pdf_bytes = std::fs::read(&pdf_path).expect("read pdf");
        assert!(pdf_bytes.starts_with(b"%PDF-1.4"));
        assert!(pdf_bytes.ends_with(b"%%EOF\n") || pdf_bytes.ends_with(b"%%EOF"));

        // SPV + inspect_spv round-trip
        let spv_path = dir.path.join("report.spv");
        let spv_res = export_output_with_context(None, syntax, "spv", &spv_path, &ctx)
            .expect("export spv");
        assert!(spv_res.bytes_written > 200);

        let spv = inspect_spv(&spv_path).expect("inspect exported spv");
        assert_eq!(spv.file_name, "report.spv");
        assert!(spv.tables_count >= 1, "expected >= 1 table in SPV");
        assert!(spv.html.contains("<table class=\"sh-table\">"));
        assert!(spv.csv.contains("Descriptive Statistics"));
    }

    #[test]
    fn production_verifier_rejects_untrusted_keys() {
        let (signing, _) = make_test_keypair();
        let fake_key = sign_sbh1(&signing, Tier::Pro, "spoof@example.com", 0);
        assert!(stubhead_licence::verify(&fake_key).is_err());
        let info = engine_info();
        assert_eq!(info["ctables_ready"], true);
    }
}
