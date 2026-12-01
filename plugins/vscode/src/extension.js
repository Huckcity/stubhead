"use strict";

const vscode = require("vscode");
const { spawn } = require("node:child_process");
const { writeFile, unlink } = require("node:fs/promises");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { randomUUID } = require("node:crypto");
const { tablesFromCsv } = require("./csv");

let panel = null;

function escapeHtml(value) {
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function render(tables, subtitle) {
  const config = vscode.workspace.getConfiguration("stubhead");
  const binary = config.get("binaryPath") || "stubhead";
  const body = tables.length
    ? tables
        .map((table) => {
          const head = table.headers.map((h) => `<th>${escapeHtml(h)}</th>`).join("");
          const rows = table.rows
            .map(
              (row) =>
                `<tr>${row
                  .map((cell, index) => `<td${index === 0 ? ' class="label"' : ""}>${escapeHtml(cell)}</td>`)
                  .join("")}</tr>`
            )
            .join("");
          return `<section><h2>${escapeHtml(table.title)}</h2><div class="scroll"><table><thead><tr>${head}</tr></thead><tbody>${rows}</tbody></table></div></section>`;
        })
        .join("")
    : `<p class="empty">No tables were produced.</p>`;
  const html = `<!doctype html><html><head><meta charset="utf-8"><style>
    body{font-family:var(--vscode-font-family);color:var(--vscode-foreground);padding:12px 16px;font-size:13px}
    h1{font-size:15px;font-weight:600;margin:0 0 4px}h2{font-size:13px;margin:18px 0 6px;font-weight:600}
    .sub{color:var(--vscode-descriptionForeground);margin:0 0 8px}
    .scroll{overflow:auto;border:1px solid var(--vscode-panel-border)}
    table{border-collapse:collapse;font-variant-numeric:tabular-nums;white-space:nowrap}
    th,td{padding:4px 10px;border-bottom:1px solid var(--vscode-panel-border);border-right:1px solid var(--vscode-panel-border);text-align:right}
    th{text-align:right;background:var(--vscode-editorWidget-background);font-weight:600}
    td.label,th:first-child{text-align:left}
    .empty{color:var(--vscode-descriptionForeground)}
  </style></head><body><h1>Stubhead output</h1><p class="sub">${escapeHtml(subtitle)}</p>${body}</body></html>`;
  if (!panel) {
    panel = vscode.window.createWebviewPanel("stubheadOutput", "Stubhead output", vscode.ViewColumn.Beside, {
      enableScripts: false,
    });
    panel.onDidDispose(() => {
      panel = null;
    });
  }
  panel.webview.html = html;
  panel.reveal(vscode.ViewColumn.Beside, true);
  return binary;
}

function run(binary, syntaxPath, cwd, licence) {
  return new Promise((resolve, reject) => {
    const env = { ...process.env };
    if (licence) env.STUBHEAD_LICENCE = licence;
    const child = spawn(binary, ["run", syntaxPath], { cwd, env, stdio: ["ignore", "pipe", "pipe"] });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      if (stdout.length > 40 * 1024 * 1024) child.kill();
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, stdout, stderr }));
  });
}

async function runSyntax(source, documentPath) {
  const config = vscode.workspace.getConfiguration("stubhead");
  const binary = config.get("binaryPath") || "stubhead";
  const licence = config.get("licence") || "";
  const cwd = documentPath ? require("node:path").dirname(documentPath) : process.cwd();
  const temp = join(tmpdir(), `stubhead-${randomUUID()}.sps`);
  try {
    await writeFile(temp, source, "utf8");
    const result = await run(binary, temp, cwd, licence);
    if (result.code !== 0) {
      vscode.window.showErrorMessage(`Stubhead: ${(result.stderr || "run failed").trim().split("\n").pop()}`);
      return;
    }
    const tables = tablesFromCsv(result.stdout);
    render(tables, documentPath ? require("node:path").basename(documentPath) : "selection");
    if (!tables.length && result.stderr.trim()) {
      vscode.window.showWarningMessage(`Stubhead: ${result.stderr.trim().split("\n").pop()}`);
    }
  } finally {
    await unlink(temp).catch(() => {});
  }
}

function activate(context) {
  context.subscriptions.push(
    vscode.commands.registerCommand("stubhead.runFile", async () => {
      const editor = vscode.window.activeTextEditor;
      if (!editor) return vscode.window.showInformationMessage("Open an .sps file first.");
      await runSyntax(editor.document.getText(), editor.document.uri.fsPath);
    }),
    vscode.commands.registerCommand("stubhead.runSelection", async () => {
      const editor = vscode.window.activeTextEditor;
      if (!editor) return vscode.window.showInformationMessage("Open an .sps file first.");
      const selection = editor.document.getText(editor.selection);
      await runSyntax(selection.trim() ? selection : editor.document.getText(), editor.document.uri.fsPath);
    })
  );
}

function deactivate() {}

module.exports = { activate, deactivate };
