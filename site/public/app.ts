const byId = (id) => document.getElementById(id);
const chooseFileButton = byId("choose-file");
const fileInput = byId("file-input");
const dropzone = byId("dropzone");
const useDemoButton = byId("use-demo");
const runButton = byId("run");
const syntaxInput = byId("syntax");
const datasetStatus = byId("dataset-status");
const datasetSummary = byId("dataset-summary");
const datasetEmpty = byId("dataset-empty");
const datasetDetail = byId("dataset-detail");
const datasetError = byId("dataset-error");
const outputEmpty = byId("output-empty");
const outputError = byId("output-error");
const outputResults = byId("output-results");
const outputTableWrap = byId("output-table-wrap");
const outputStatus = byId("output-status");
const runStatus = byId("run-status");
const downloadCsvButton = byId("download-csv");
const downloadHtmlButton = byId("download-html");

let activeDataset = null;
let outputCsv = "";
let isRunning = false;

function setBusy(button, busy, label) {
  button.disabled = busy;
  button.setAttribute("aria-busy", String(busy));
  if (label) button.textContent = busy ? label : button.dataset.idleLabel;
}

useDemoButton.dataset.idleLabel = useDemoButton.textContent;
runButton.dataset.idleLabel = runButton.textContent;

function showDatasetError(message) {
  datasetError.textContent = message;
  datasetError.hidden = false;
  datasetStatus.textContent = "LOAD ERROR";
  datasetStatus.classList.add("status-error");
}

function clearDatasetError() {
  datasetError.textContent = "";
  datasetError.hidden = true;
  datasetStatus.classList.remove("status-error");
}

function showOutputEmpty() {
  outputEmpty.hidden = false;
  outputError.hidden = true;
  outputResults.hidden = true;
  downloadCsvButton.disabled = true;
  downloadHtmlButton.disabled = true;
  outputCsv = "";
}

function updateRunAvailability() {
  const syntaxIsEmpty = syntaxInput.value.trim() === "";
  runButton.disabled = !activeDataset || isRunning || syntaxIsEmpty;
  if (!isRunning && activeDataset && syntaxIsEmpty) runStatus.textContent = "Enter syntax to enable Run.";
  else if (runStatus.textContent === "Enter syntax to enable Run.") runStatus.textContent = "";
}

function describeValue(value) {
  if (value === null || value === undefined || value === "") return "—";
  return String(value);
}

function renderDictionary(variables) {
  const list = byId("variable-list");
  list.replaceChildren();
  variables.forEach((variable, index) => {
    const item = document.createElement("li");
    item.className = "variable-item";

    const top = document.createElement("div");
    top.className = "variable-topline";
    const serial = document.createElement("span");
    serial.className = "variable-serial";
    serial.textContent = String(index + 1).padStart(2, "0");
    const name = document.createElement("code");
    name.className = "variable-name";
    name.textContent = describeValue(variable.name);
    const type = document.createElement("span");
    type.className = "variable-type";
    type.textContent = describeValue(variable.type);
    top.append(serial, name, type);

    const label = document.createElement("p");
    label.className = "variable-label";
    label.textContent = describeValue(variable.label);

    const facts = document.createElement("div");
    facts.className = "variable-facts";
    const format = document.createElement("span");
    format.textContent = `FORMAT ${describeValue(variable.format)}`;
    const measure = document.createElement("span");
    measure.textContent = `MEASURE ${describeValue(variable.measure)}`;
    facts.append(format, measure);

    item.append(top, label, facts);
    if (Array.isArray(variable.value_labels) && variable.value_labels.length) {
      const labels = document.createElement("p");
      labels.className = "value-labels";
      labels.textContent = `VALUES  ${variable.value_labels.map((entry) => `${describeValue(entry.value)} = ${describeValue(entry.label)}`).join(" · ")}`;
      item.append(labels);
    }
    list.append(item);
  });
}

function renderTable(container, columns, rows, captionText, className) {
  const table = document.createElement("table");
  table.className = className;
  const caption = document.createElement("caption");
  caption.className = "visually-hidden";
  caption.textContent = captionText;
  table.append(caption);
  const thead = document.createElement("thead");
  const headingRow = document.createElement("tr");
  columns.forEach((column, index) => {
    const cell = document.createElement("th");
    cell.scope = "col";
    cell.textContent = String(column);
    if (index === 0) cell.classList.add("row-index-heading");
    headingRow.append(cell);
  });
  thead.append(headingRow);
  table.append(thead);

  const tbody = document.createElement("tbody");
  rows.forEach((row, rowIndex) => {
    const tr = document.createElement("tr");
    const indexCell = document.createElement("th");
    indexCell.scope = "row";
    indexCell.className = "row-index";
    indexCell.textContent = String(rowIndex + 1).padStart(3, "0");
    tr.append(indexCell);
    row.forEach((value) => {
      const cell = document.createElement("td");
      cell.textContent = value === null || value === undefined ? "" : String(value);
      tr.append(cell);
    });
    tbody.append(tr);
  });
  table.append(tbody);
  container.replaceChildren(table);
  return table;
}

function renderDataset(dataset) {
  activeDataset = dataset;
  clearDatasetError();
  datasetEmpty.hidden = true;
  datasetDetail.hidden = false;
  byId("dataset-file-name").textContent = dataset.filename;
  byId("dataset-case-count").textContent = `${Number(dataset.n_cases).toLocaleString()} CASES`;
  byId("variable-count").textContent = `${dataset.variables.length} FIELDS`;
  byId("preview-count").textContent = `${dataset.preview.rows.length} shown`;
  datasetStatus.textContent = "READY";
  datasetStatus.classList.remove("status-error");
  datasetStatus.classList.add("status-ready");
  datasetSummary.textContent = `${Number(dataset.n_cases).toLocaleString()} cases · ${dataset.variables.length} variables · ${dataset.filename}`;
  renderDictionary(dataset.variables);
  renderTable(
    byId("preview-table-wrap"),
    dataset.preview.columns,
    dataset.preview.rows,
    `First ${dataset.preview.rows.length} rows of ${dataset.filename}`,
    "data-table preview-table",
  );
  if (!syntaxInput.value.trim()) {
    const demoFields = ["age", "income", "satisfaction"];
    const hasDemoFields = demoFields.every((name) => dataset.variables.some((variable) => variable.name === name && variable.type === "numeric"));
    const numericFields = dataset.variables.filter((variable) => variable.type === "numeric").slice(0, 8).map((variable) => variable.name);
    const fields = hasDemoFields ? demoFields : numericFields;
    if (fields.length) syntaxInput.value = `DESCRIPTIVES VARIABLES=${fields.join(" ")}.`;
    else if (dataset.variables.length) syntaxInput.value = `FREQUENCIES VARIABLES=${dataset.variables.slice(0, 8).map((variable) => variable.name).join(" ")}.`;
  }
  showOutputEmpty();
  runStatus.textContent = "";
  updateRunAvailability();
}

async function responseJson(response) {
  let payload;
  try {
    payload = await response.json();
  } catch {
    throw new Error("The workbench returned an unreadable response.");
  }
  if (!response.ok) {
    const message = payload && typeof payload === "object" && "error" in payload && typeof payload.error === "string"
      ? payload.error
      : `Request failed (${response.status}).`;
    const failure = new Error(message);
    if (payload && typeof payload === "object" && "code" in payload) failure.code = payload.code;
    throw failure;
  }
  return payload;
}

async function loadDemo() {
  clearDatasetError();
  setBusy(useDemoButton, true, "Loading demo…");
  datasetStatus.textContent = "LOADING";
  chooseFileButton.disabled = true;
  fileInput.disabled = true;
  try {
    const response = await fetch("/api/demo");
    renderDataset(await responseJson(response));
  } catch (error) {
    showDatasetError(error instanceof Error ? error.message : "Demo dataset could not be loaded.");
  } finally {
    setBusy(useDemoButton, false, useDemoButton.dataset.idleLabel);
    chooseFileButton.disabled = false;
    fileInput.disabled = false;
  }
}

async function inspectFile(file) {
  clearDatasetError();
  if (!file) return;
  const extension = file.name.toLowerCase().split(".").pop();
  if (extension !== "sav" && extension !== "zsav") {
    showDatasetError("Choose a .sav or .zsav file.");
    return;
  }
  chooseFileButton.disabled = true;
  fileInput.disabled = true;
  useDemoButton.disabled = true;
  chooseFileButton.classList.add("is-loading");
  chooseFileButton.setAttribute("aria-busy", "true");
  datasetStatus.textContent = "INSPECTING";
  const form = new FormData();
  form.append("file", file);
  try {
    const response = await fetch("/api/inspect", { method: "POST", body: form });
    renderDataset(await responseJson(response));
  } catch (error) {
    showDatasetError(error instanceof Error ? error.message : "This dataset could not be inspected.");
  } finally {
    useDemoButton.disabled = false;
    chooseFileButton.disabled = false;
    fileInput.disabled = false;
    chooseFileButton.classList.remove("is-loading");
    chooseFileButton.removeAttribute("aria-busy");
    fileInput.value = "";
  }
}

function parseCsv(source) {
  const rows = [];
  let row = [];
  let field = "";
  let quoted = false;
  for (let index = 0; index < source.length; index += 1) {
    const character = source[index];
    if (quoted) {
      if (character === '"' && source[index + 1] === '"') {
        field += '"';
        index += 1;
      } else if (character === '"') {
        quoted = false;
      } else {
        field += character;
      }
    } else if (character === '"') {
      quoted = true;
    } else if (character === ",") {
      row.push(field);
      field = "";
    } else if (character === "\n" || character === "\r") {
      if (character === "\r" && source[index + 1] === "\n") index += 1;
      row.push(field);
      field = "";
      if (row.some((value) => value !== "")) rows.push(row);
      row = [];
    } else {
      field += character;
    }
  }
  if (field !== "" || row.length) {
    row.push(field);
    if (row.some((value) => value !== "")) rows.push(row);
  }
  return rows;
}
function parseResultTables(source) {
  const rows = parseCsv(source);
  if (!rows.length) return [];
  const hasTitles = rows.some((row) => row.length === 1 && row[0].startsWith("Table: "));
  if (!hasTitles) return [{ title: "Analysis results", headers: rows[0], rows: rows.slice(1) }];

  const tables = [];
  let current = null;
  let awaitingHeaders = false;
  for (const row of rows) {
    if (row.length === 1 && row[0].startsWith("Table: ")) {
      if (current) tables.push(current);
      current = { title: row[0].slice("Table: ".length), headers: [], rows: [] };
      awaitingHeaders = true;
    } else if (current && awaitingHeaders) {
      const leadingColumns = row.findIndex((value) => value !== "");
      current.headers = row.map((value, index) => {
        if (value) return value;
        if (index >= leadingColumns) return "";
        if (leadingColumns === 1) return "Variable";
        return index === 0 ? "Status" : "Category";
      });
      awaitingHeaders = false;
    } else if (current) {
      current.rows.push(row);
    }
  }
  if (current) tables.push(current);
  return tables;
}

function renderResultTables(tables) {
  const content = document.createDocumentFragment();
  for (const result of tables) {
    const section = document.createElement("section");
    section.className = "result-table-section";
    const heading = document.createElement("h3");
    heading.className = "result-table-title";
    heading.textContent = result.title;
    const scroll = document.createElement("div");
    scroll.className = "table-scroll output-table-scroll";
    renderTable(scroll, result.headers, result.rows, `${result.title} results`, "data-table results-table");
    section.append(heading, scroll);
    content.append(section);
  }
  outputTableWrap.replaceChildren(content);
}
async function runSyntax() {
  if (!activeDataset || isRunning || !syntaxInput.value.trim()) return;
  isRunning = true;
  runButton.disabled = true;
  runButton.setAttribute("aria-busy", "true");
  runButton.textContent = "Running…";
  runStatus.textContent = "Running syntax…";
  outputEmpty.hidden = true;
  outputError.hidden = true;
  outputResults.hidden = true;
  downloadCsvButton.disabled = true;
  downloadHtmlButton.disabled = true;
  const startedAt = performance.now();
  try {
    const response = await fetch("/api/run", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ datasetId: activeDataset.datasetId, syntax: syntaxInput.value }),
    });
    const result = await responseJson(response);
    outputCsv = result.csv || "";
    if (result.exitCode !== 0) {
      byId("output-error-message").textContent = result.stderr || `Stubhead exited with status ${result.exitCode}.`;
      outputError.hidden = false;
      runStatus.textContent = result.exitCode === null ? "Run timed out." : `Run stopped · exit ${result.exitCode}.`;
      return;
    }
    const tables = parseResultTables(outputCsv);
    if (!tables.length) {
      byId("output-error-message").textContent = result.stderr || "No table was produced. Try a supported procedure such as DESCRIPTIVES or FREQUENCIES.";
      outputError.hidden = false;
      runStatus.textContent = "Run finished without a table.";
      return;
    }
    const rowCount = tables.reduce((count, table) => count + table.rows.length, 0);
    renderResultTables(tables);
    outputStatus.textContent = `${tables.length} ${tables.length === 1 ? "table" : "tables"} · ${rowCount} ${rowCount === 1 ? "row" : "rows"} · ${((performance.now() - startedAt) / 1000).toFixed(2)} s`;
    outputResults.hidden = false;
    downloadCsvButton.disabled = false;
    downloadHtmlButton.disabled = false;
    runStatus.textContent = "Run complete.";
  } catch (error) {
    byId("output-error-message").textContent = error instanceof Error ? error.message : "The analysis could not be run.";
    if (error && typeof error === "object" && "code" in error && error.code === "LICENCE_REQUIRED") {
      const upgradeDialog = byId("upgrade-dialog");
      if (!upgradeDialog.open) upgradeDialog.showModal();
    }
    outputError.hidden = false;
    runStatus.textContent = "Run failed.";
  } finally {
    isRunning = false;
    updateRunAvailability();
    runButton.textContent = runButton.dataset.idleLabel;
  }
}

function downloadBlob(content, type, filename) {
  const url = URL.createObjectURL(new Blob([content], { type }));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function downloadHtml() {
  const sections = [...outputTableWrap.querySelectorAll(".result-table-section")];
  if (!sections.length) return;
  const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Stubhead analysis output</title><style>:root{--ink:#1c2a26;--rule:#d4d0c3;--inset:#eeeade}body{font:14px system-ui,sans-serif;color:var(--ink);margin:2rem}.result-table-title{font:600 16px system-ui,sans-serif;margin:1.5rem 0 .5rem}table{border-collapse:collapse;max-width:100%;overflow:auto}th,td{border:1px solid var(--rule);padding:.45rem .6rem;text-align:left;white-space:nowrap}th{background:var(--inset)}caption{font-weight:700;margin-bottom:1rem}.visually-hidden{position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0}</style></head><body>${sections.map((section) => section.outerHTML).join("")}</body></html>`;
  downloadBlob(html, "text/html;charset=utf-8", "stubhead-output.html");
}

useDemoButton.addEventListener("click", loadDemo);
fileInput.addEventListener("change", () => inspectFile(fileInput.files?.[0]));
chooseFileButton.addEventListener("click", () => fileInput.click());
const upgradeDialog = byId("upgrade-dialog");
byId("close-upgrade").addEventListener("click", () => upgradeDialog.close());
byId("close-upgrade-secondary").addEventListener("click", () => upgradeDialog.close());
upgradeDialog.addEventListener("click", (event) => {
  if (event.target === upgradeDialog) upgradeDialog.close();
});
for (const eventName of ["dragenter", "dragover"]) {
  dropzone.addEventListener(eventName, (event) => {
    event.preventDefault();
    dropzone.classList.add("is-over");
  });
}
for (const eventName of ["dragleave", "drop"]) {
  dropzone.addEventListener(eventName, (event) => {
    event.preventDefault();
    dropzone.classList.remove("is-over");
  });
}
dropzone.addEventListener("drop", (event) => {
  const file = event.dataTransfer?.files?.[0];
  if (file) inspectFile(file);
});
for (const button of document.querySelectorAll("[data-sample]")) {
  button.addEventListener("click", () => {
    const samples = {
      descriptives: "DESCRIPTIVES VARIABLES=age income satisfaction.",
      frequencies: "FREQUENCIES VARIABLES=region satisfaction.",
    };
    syntaxInput.value = samples[button.dataset.sample] || "";
    updateRunAvailability();
    syntaxInput.focus();
  });
}
runButton.addEventListener("click", runSyntax);
syntaxInput.addEventListener("input", updateRunAvailability);
syntaxInput.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
    event.preventDefault();
    runSyntax();
  }
});
downloadCsvButton.addEventListener("click", () => {
  if (outputCsv) downloadBlob(outputCsv, "text/csv;charset=utf-8", "stubhead-output.csv");
});
downloadHtmlButton.addEventListener("click", downloadHtml);
