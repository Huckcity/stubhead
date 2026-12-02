//! Tauri v2 application entry point and IPC command wiring for Stubhead Desktop.

pub mod engine;

use std::path::PathBuf;

use engine::{
    DatasetInspection, EngineError, ExportResult, LicenceStatus, RunResult, SpvInspection,
};

#[tauri::command]
fn cmd_inspect_demo_dataset() -> Result<DatasetInspection, EngineError> {
    engine::inspect_demo_dataset()
}

#[tauri::command]
fn cmd_inspect_dataset(path: String) -> Result<DatasetInspection, EngineError> {
    engine::inspect_dataset(&PathBuf::from(path))
}

#[tauri::command]
fn cmd_run_syntax(
    dataset_path: Option<String>,
    syntax: String,
    allow_demo: bool,
) -> Result<RunResult, EngineError> {
    let path_buf = dataset_path.map(PathBuf::from);
    engine::run_syntax(path_buf.as_deref(), &syntax, allow_demo)
}

#[tauri::command]
fn cmd_export_output(
    dataset_path: Option<String>,
    syntax: String,
    format: String,
    out_path: String,
) -> Result<ExportResult, EngineError> {
    let path_buf = dataset_path.map(PathBuf::from);
    engine::export_output(path_buf.as_deref(), &syntax, &format, &PathBuf::from(out_path))
}

#[tauri::command]
fn cmd_licence_status() -> LicenceStatus {
    engine::licence_status()
}

#[tauri::command]
fn cmd_activate_licence(key: String) -> Result<LicenceStatus, EngineError> {
    engine::activate_licence(&key)
}

#[tauri::command]
fn cmd_clear_licence() -> Result<LicenceStatus, EngineError> {
    engine::clear_licence()
}

#[tauri::command]
fn cmd_inspect_spv(path: String) -> Result<SpvInspection, EngineError> {
    engine::inspect_spv(&PathBuf::from(path))
}

#[tauri::command]
fn cmd_engine_info() -> serde_json::Value {
    engine::engine_info()
}

/// Launches the Tauri v2 desktop application.
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            cmd_inspect_demo_dataset,
            cmd_inspect_dataset,
            cmd_run_syntax,
            cmd_export_output,
            cmd_licence_status,
            cmd_activate_licence,
            cmd_clear_licence,
            cmd_inspect_spv,
            cmd_engine_info,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Stubhead Desktop");
}
