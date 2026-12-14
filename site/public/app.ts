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
const outputFormattedView = byId("output-formatted-view");
const outputCsvView = byId("output-csv-view");
const outputRawCsv = byId("output-raw-csv");
const outputStatus = byId("output-status");
const runStatus = byId("run-status");
const tabFormatted = byId("tab-formatted");
const tabCsv = byId("tab-csv");
const downloadCsvButton = byId("download-csv");
const downloadHtmlButton = byId("download-html");
const downloadXlsxButton = byId("download-xlsx");
const downloadSpvButton = byId("download-spv");
const downloadPdfButton = byId("download-pdf");

const accountSignedOut = byId("account-signed-out");
const accountSignedIn = byId("account-signed-in");
const accountTierBadge = byId("account-tier-badge");
const accountEmail = byId("account-email");
const openActivateButton = byId("open-activate");
const signOutButton = byId("sign-out");
const activateDialog = byId("activate-dialog");
const activateForm = byId("activate-form");
const activateKeyInput = byId("activate-key-input");
const activateSubmitButton = byId("activate-submit");
const activateError = byId("activate-error");
const upgradeDialog = byId("upgrade-dialog");

const accountPanels = byId("account-panels");
const projectsCount = byId("projects-count");
const projectForm = byId("project-form");
const projectNameInput = byId("project-name");
const saveProjectButton = byId("save-project");
const resetProjectButton = byId("reset-project");
const projectsStatus = byId("projects-status");
const projectsList = byId("projects-list");

const teamSeatsPanel = byId("team-seats-panel");
const seatsQuota = byId("seats-quota");
const seatForm = byId("seat-form");
const seatEmailInput = byId("seat-email-input");
const addSeatButton = byId("add-seat");
const newSeatBanner = byId("new-seat-banner");
const newSeatKeyEl = byId("new-seat-key");
const copyNewSeatButton = byId("copy-new-seat");
const seatsStatus = byId("seats-status");
const seatsList = byId("seats-list");

let activeDataset = null;
let outputCsv = "";
let outputHtml = "";
let activeView = "formatted";
let isRunning = false;
let currentAccount = null;
let editingProjectId = null;

const SAMPLES = {
  descriptives: "DESCRIPTIVES VARIABLES=age income satisfaction.",
  frequencies: "FREQUENCIES VARIABLES=region satisfaction.",
  crosstabs: "CROSSTABS /TABLES=region BY satisfaction /STATISTICS=CHISQ.",
  ttest: "T-TEST VARIABLES=income /TESTVAL=65000.",
  regression: "REGRESSION /DEPENDENT=income /METHOD=ENTER age satisfaction.",
  ctables: "CTABLES /TABLE region [C] BY satisfaction [C][COUNT F40.0, ROWPCT.COUNT PCT40.1].",
  oneway: "ONEWAY income BY region /STATISTICS DESCRIPTIVES.",
  graph: "GRAPH /BAR(SIMPLE)=COUNT BY region.",
  recode: [
    "RECODE age (LOWEST THRU 34=1) (35 THRU 54=2) (55 THRU HIGHEST=3) INTO ageband.",
    "VARIABLE LABELS ageband 'Age band'.",
    "VALUE LABELS ageband 1 '18-34' 2 '35-54' 3 '55+'.",
    "CTABLES /TABLE ageband [C] BY satisfaction [C][COUNT F40.0, ROWPCT.COUNT PCT40.1].",
  ].join("\n"),
  inline: [
    "DATA LIST LIST /group score.",
    "BEGIN DATA",
    "1 12",
    "1 15",
    "1 11",
    "2 18",
    "2 20",
    "2 17",
    "END DATA.",
    "VALUE LABELS group 1 'Control' 2 'Treatment'.",
    "T-TEST GROUPS=group(1 2) /VARIABLES=score.",
  ].join("\n"),
};

const SAFE_HTML_TAGS = new Set([
  "h2", "h3", "h4", "h5", "p", "div", "span", "pre", "code", "ol", "ul", "li",
  "table", "caption", "thead", "tbody", "tfoot", "tr", "th", "td",
  "figure", "figcaption", "br", "hr", "strong", "em", "small", "sub", "sup",
]);
const SAFE_HTML_ATTRS = new Set(["class", "colspan", "rowspan", "scope", "align", "title", "aria-label", "role"]);

const SVG_NS = "http://www.w3.org/2000/svg";
const SAFE_SVG_TAGS = new Set([
  "svg", "g", "rect", "circle", "ellipse", "line", "polyline", "polygon", "path",
  "text", "tspan", "title", "desc", "defs", "clippath", "lineargradient", "radialgradient", "stop",
]);
const SVG_TAG_CASE = {
  clippath: "clipPath",
  lineargradient: "linearGradient",
  radialgradient: "radialGradient",
};
const SAFE_SVG_ATTRS = new Set([
  "viewbox", "width", "height", "x", "y", "x1", "y1", "x2", "y2", "cx", "cy", "r", "rx", "ry",
  "d", "points", "fill", "fill-opacity", "stroke", "stroke-width", "stroke-dasharray",
  "stroke-linecap", "stroke-linejoin", "stroke-opacity", "opacity", "transform",
  "text-anchor", "dominant-baseline", "font-size", "font-family", "font-weight",
  "class", "id", "offset", "stop-color", "stop-opacity", "preserveaspectratio", "role", "aria-label",
]);
const SVG_ATTR_CASE = {
  viewbox: "viewBox",
  preserveaspectratio: "preserveAspectRatio",
};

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

function setOutputActionsEnabled(enabled) {
  downloadCsvButton.disabled = !enabled || !outputCsv;
  downloadHtmlButton.disabled = !enabled;
  downloadXlsxButton.disabled = !enabled || !activeDataset;
  downloadSpvButton.disabled = !enabled || !activeDataset;
  downloadPdfButton.disabled = !enabled || !activeDataset;
  tabFormatted.disabled = !enabled;
  tabCsv.disabled = !enabled || !outputCsv;
}

function setOutputView(mode) {
  activeView = mode;
  const isFormatted = mode === "formatted";
  tabFormatted.classList.toggle("is-active", isFormatted);
  tabFormatted.setAttribute("aria-selected", String(isFormatted));
  tabCsv.classList.toggle("is-active", !isFormatted);
  tabCsv.setAttribute("aria-selected", String(!isFormatted));
  outputFormattedView.hidden = !isFormatted;
  outputCsvView.hidden = isFormatted;
}

function showOutputEmpty() {
  outputEmpty.hidden = false;
  outputError.hidden = true;
  outputResults.hidden = true;
  outputCsv = "";
  outputHtml = "";
  outputRawCsv.textContent = "";
  outputTableWrap.replaceChildren();
  setOutputView("formatted");
  setOutputActionsEnabled(false);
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
  const idxHead = document.createElement("th");
  idxHead.scope = "col";
  idxHead.className = "row-index-heading";
  idxHead.textContent = "#";
  headingRow.append(idxHead);
  columns.forEach((column) => {
    const cell = document.createElement("th");
    cell.scope = "col";
    cell.textContent = String(column);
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

// ── Safe HTML & SVG Output Rendering ─────────────────────────────────────────

function sanitizeNode(node, inSvg = false) {
  if (node.nodeType === Node.TEXT_NODE) {
    return document.createTextNode(node.textContent || "");
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return null;
  const rawTag = node.tagName.toLowerCase();

  if (rawTag === "svg" || inSvg) {
    if (!SAFE_SVG_TAGS.has(rawTag)) return null;
    const tag = SVG_TAG_CASE[rawTag] || rawTag;
    const el = document.createElementNS(SVG_NS, tag);
    for (const attr of node.attributes) {
      const name = attr.name.toLowerCase();
      if (name.startsWith("on") || !SAFE_SVG_ATTRS.has(name)) continue;
      const val = attr.value;
      if (/javascript:/i.test(val)) continue;
      el.setAttribute(SVG_ATTR_CASE[name] || name, val);
    }
    for (const child of node.childNodes) {
      const safeChild = sanitizeNode(child, true);
      if (safeChild) el.append(safeChild);
    }
    return el;
  }

  if (!SAFE_HTML_TAGS.has(rawTag)) return null;
  const el = document.createElement(rawTag);
  for (const attr of node.attributes) {
    const name = attr.name.toLowerCase();
    if (name.startsWith("on") || !SAFE_HTML_ATTRS.has(name)) continue;
    el.setAttribute(name, attr.value);
  }
  for (const child of node.childNodes) {
    const safeChild = sanitizeNode(child, false);
    if (safeChild) el.append(safeChild);
  }
  if (rawTag === "table") {
    const wrapper = document.createElement("div");
    wrapper.className = "table-scroll output-table-scroll sh-table-wrap";
    wrapper.append(el);
    return wrapper;
  }
  return el;
}

function renderSanitizedHtml(htmlSource) {
  const parser = new DOMParser();
  const parsed = parser.parseFromString(htmlSource, "text/html");
  const frag = document.createDocumentFragment();
  let itemCount = 0;
  for (const child of parsed.body.childNodes) {
    const safe = sanitizeNode(child, false);
    if (!safe) continue;
    if (safe.nodeType === Node.ELEMENT_NODE) itemCount += 1;
    frag.append(safe);
  }
  if (!itemCount) return 0;
  outputTableWrap.replaceChildren(frag);
  return itemCount;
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
  setOutputActionsEnabled(false);
  const startedAt = performance.now();
  try {
    const response = await fetch("/api/run", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ datasetId: activeDataset.datasetId, syntax: syntaxInput.value, format: "both" }),
    });
    const result = await responseJson(response);
    outputCsv = result.csv || "";
    outputHtml = result.html || "";
    outputRawCsv.textContent = outputCsv;
    if (result.exitCode !== 0) {
      byId("output-error-message").textContent = result.stderr || `Stubhead exited with status ${result.exitCode}.`;
      outputError.hidden = false;
      runStatus.textContent = result.exitCode === null ? "Run timed out." : `Run stopped · exit ${result.exitCode}.`;
      return;
    }

    const tables = parseResultTables(outputCsv);
    const renderedHtmlCount = outputHtml ? renderSanitizedHtml(outputHtml) : 0;
    if (!renderedHtmlCount && !tables.length) {
      byId("output-error-message").textContent = result.stderr || "No table or chart was produced. Try a supported procedure such as DESCRIPTIVES or FREQUENCIES.";
      outputError.hidden = false;
      runStatus.textContent = "Run finished without output.";
      return;
    }
    if (!renderedHtmlCount && tables.length) {
      renderResultTables(tables);
    }

    const tableCount = outputTableWrap.querySelectorAll("table").length || tables.length;
    const chartCount = outputTableWrap.querySelectorAll("svg, figure.sh-chart").length;
    const elapsed = ((performance.now() - startedAt) / 1000).toFixed(2);
    const parts = [];
    if (tableCount) parts.push(`${tableCount} ${tableCount === 1 ? "table" : "tables"}`);
    if (chartCount) parts.push(`${chartCount} ${chartCount === 1 ? "chart" : "charts"}`);
    if (!parts.length) parts.push(`${renderedHtmlCount} output items`);
    parts.push(`${elapsed} s`);
    outputStatus.textContent = parts.join(" · ");

    outputResults.hidden = false;
    setOutputView(activeView === "csv" && outputCsv ? "csv" : "formatted");
    setOutputActionsEnabled(true);
    runStatus.textContent = "Run complete.";
  } catch (error) {
    byId("output-error-message").textContent = error instanceof Error ? error.message : "The analysis could not be run.";
    if (error && typeof error === "object" && "code" in error && error.code === "LICENCE_REQUIRED") {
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
  const url = URL.createObjectURL(content instanceof Blob ? content : new Blob([content], { type }));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function downloadHtml() {
  if (outputHtml) {
    downloadBlob(outputHtml, "text/html;charset=utf-8", "stubhead-output.html");
    return;
  }
  const sections = [...outputTableWrap.querySelectorAll(".result-table-section")];
  if (!sections.length) return;
  const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Stubhead analysis output</title><style>:root{--ink:#1c2a26;--rule:#d4d0c3;--inset:#eeeade}body{font:14px system-ui,sans-serif;color:var(--ink);margin:2rem}.result-table-title{font:600 16px system-ui,sans-serif;margin:1.5rem 0 .5rem}table{border-collapse:collapse;max-width:100%;overflow:auto}th,td{border:1px solid var(--rule);padding:.45rem .6rem;text-align:left;white-space:nowrap}th{background:var(--inset)}caption{font-weight:700;margin-bottom:1rem}.visually-hidden{position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0}</style></head><body>${sections.map((section) => section.outerHTML).join("")}</body></html>`;
  downloadBlob(html, "text/html;charset=utf-8", "stubhead-output.html");
}

async function downloadBinaryExport(format, button) {
  if (!activeDataset || !syntaxInput.value.trim()) return;
  const origLabel = button.textContent;
  button.disabled = true;
  button.textContent = "…";
  try {
    const response = await fetch("/api/export", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ datasetId: activeDataset.datasetId, syntax: syntaxInput.value, format }),
    });
    if (!response.ok) {
      await responseJson(response);
      return;
    }
    const blob = await response.blob();
    downloadBlob(blob, blob.type || "application/octet-stream", `stubhead-output.${format}`);
    runStatus.textContent = `Exported ${format.toUpperCase()}.`;
  } catch (error) {
    runStatus.textContent = error instanceof Error ? error.message : `Could not export ${format.toUpperCase()}.`;
  } finally {
    button.textContent = origLabel;
    button.disabled = false;
  }
}

// ── Account, Saved Projects & Team Seats ─────────────────────────────────────

function updateAccountUi(account) {
  currentAccount = account && account.authenticated ? account : null;
  if (!currentAccount) {
    accountSignedOut.hidden = false;
    accountSignedIn.hidden = true;
    accountPanels.hidden = true;
    teamSeatsPanel.hidden = true;
    editingProjectId = null;
    resetProjectButton.hidden = true;
    saveProjectButton.textContent = "Save syntax";
    return;
  }

  accountSignedOut.hidden = true;
  accountSignedIn.hidden = false;
  accountTierBadge.textContent = `${String(currentAccount.tier || "PRO").toUpperCase()}${currentAccount.isSeat ? " SEAT" : ""}`;
  accountEmail.textContent = currentAccount.email || "";
  accountPanels.hidden = false;

  const canManageTeam = !currentAccount.isSeat && (currentAccount.tier === "team" || currentAccount.tier === "site");
  teamSeatsPanel.hidden = !canManageTeam;

  void loadProjects();
  if (canManageTeam) void loadTeamSeats();
}

async function refreshAccount() {
  try {
    const response = await fetch("/api/me");
    const data = await responseJson(response);
    updateAccountUi(data);
  } catch {
    updateAccountUi(null);
  }
}

async function loadProjects() {
  if (!currentAccount) return;
  try {
    const data = await responseJson(await fetch("/api/projects"));
    const projects = Array.isArray(data.projects) ? data.projects : [];
    projectsCount.textContent = `${projects.length} SAVED`;
    projectsList.replaceChildren();
    if (!projects.length) {
      const empty = document.createElement("li");
      empty.className = "record-empty";
      empty.textContent = "No saved scripts yet. Name your current syntax above to keep it.";
      projectsList.append(empty);
      return;
    }
    for (const project of projects) {
      const li = document.createElement("li");
      li.className = "record-item";
      const meta = document.createElement("div");
      meta.className = "record-meta";
      const title = document.createElement("strong");
      title.textContent = project.name;
      const sub = document.createElement("span");
      sub.textContent = project.datasetFilename ? `Dataset: ${project.datasetFilename}` : "Syntax script";
      meta.append(title, sub);

      const actions = document.createElement("div");
      actions.className = "record-actions";
      const loadBtn = document.createElement("button");
      loadBtn.type = "button";
      loadBtn.className = "button button-small button-secondary";
      loadBtn.textContent = "Load";
      loadBtn.addEventListener("click", () => {
        syntaxInput.value = project.syntax;
        projectNameInput.value = project.name;
        editingProjectId = project.id;
        saveProjectButton.textContent = "Update";
        resetProjectButton.hidden = false;
        projectsStatus.textContent = `Loaded "${project.name}".`;
        updateRunAvailability();
        syntaxInput.focus();
      });

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "button button-small button-quiet";
      delBtn.textContent = "Delete";
      delBtn.addEventListener("click", async () => {
        try {
          await responseJson(await fetch(`/api/projects/${encodeURIComponent(project.id)}`, { method: "DELETE" }));
          if (editingProjectId === project.id) {
            editingProjectId = null;
            projectNameInput.value = "";
            saveProjectButton.textContent = "Save syntax";
            resetProjectButton.hidden = true;
          }
          projectsStatus.textContent = `Deleted "${project.name}".`;
          await loadProjects();
        } catch (error) {
          projectsStatus.textContent = error instanceof Error ? error.message : "Could not delete project.";
        }
      });

      actions.append(loadBtn, delBtn);
      li.append(meta, actions);
      projectsList.append(li);
    }
  } catch (error) {
    projectsStatus.textContent = error instanceof Error ? error.message : "Could not load saved projects.";
  }
}

async function loadTeamSeats() {
  if (!currentAccount || teamSeatsPanel.hidden) return;
  try {
    const data = await responseJson(await fetch("/api/team/seats"));
    const limitLabel = data.seatsLimit === 0 ? "UNLIMITED" : String(data.seatsLimit);
    seatsQuota.textContent = `${data.activeCount} / ${limitLabel} ACTIVE`;
    seatsList.replaceChildren();
    const seats = Array.isArray(data.seats) ? data.seats : [];
    if (!seats.length) {
      const empty = document.createElement("li");
      empty.className = "record-empty";
      empty.textContent = "No seat keys issued yet. Enter a teammate's email above.";
      seatsList.append(empty);
      return;
    }
    for (const seat of seats) {
      const li = document.createElement("li");
      li.className = "record-item";
      const meta = document.createElement("div");
      meta.className = "record-meta";
      const emailEl = document.createElement("strong");
      emailEl.textContent = seat.email;
      const statusEl = document.createElement("span");
      statusEl.className = seat.status === "active" ? "seat-active" : "seat-revoked";
      statusEl.textContent = seat.status.toUpperCase();
      meta.append(emailEl, statusEl);

      const actions = document.createElement("div");
      actions.className = "record-actions";
      if (seat.status === "active") {
        const copyBtn = document.createElement("button");
        copyBtn.type = "button";
        copyBtn.className = "button button-small button-secondary";
        copyBtn.textContent = "Copy key";
        copyBtn.addEventListener("click", async () => {
          try {
            await navigator.clipboard.writeText(seat.key);
            seatsStatus.textContent = `Copied seat key for ${seat.email}.`;
          } catch {
            seatsStatus.textContent = seat.key;
          }
        });

        const revokeBtn = document.createElement("button");
        revokeBtn.type = "button";
        revokeBtn.className = "button button-small button-quiet";
        revokeBtn.textContent = "Revoke";
        revokeBtn.addEventListener("click", async () => {
          try {
            await responseJson(await fetch(`/api/team/seats/${encodeURIComponent(seat.id)}`, { method: "DELETE" }));
            seatsStatus.textContent = `Revoked seat for ${seat.email}.`;
            await loadTeamSeats();
          } catch (error) {
            seatsStatus.textContent = error instanceof Error ? error.message : "Could not revoke seat.";
          }
        });
        actions.append(copyBtn, revokeBtn);
      }
      li.append(meta, actions);
      seatsList.append(li);
    }
  } catch (error) {
    seatsStatus.textContent = error instanceof Error ? error.message : "Could not load team seats.";
  }
}

// ── Event Wiring ─────────────────────────────────────────────────────────────

useDemoButton.addEventListener("click", loadDemo);
fileInput.addEventListener("change", () => inspectFile(fileInput.files?.[0]));
chooseFileButton.addEventListener("click", () => fileInput.click());

byId("close-upgrade").addEventListener("click", () => upgradeDialog.close());
byId("close-upgrade-secondary").addEventListener("click", () => upgradeDialog.close());
byId("upgrade-sign-in").addEventListener("click", () => {
  upgradeDialog.close();
  activateError.hidden = true;
  activateDialog.showModal();
  activateKeyInput.focus();
});
upgradeDialog.addEventListener("click", (event) => {
  if (event.target === upgradeDialog) upgradeDialog.close();
});

openActivateButton.addEventListener("click", () => {
  activateError.hidden = true;
  activateKeyInput.value = "";
  activateDialog.showModal();
  activateKeyInput.focus();
});
byId("close-activate").addEventListener("click", () => activateDialog.close());
byId("close-activate-secondary").addEventListener("click", () => activateDialog.close());
activateDialog.addEventListener("click", (event) => {
  if (event.target === activateDialog) activateDialog.close();
});

activateForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  activateError.hidden = true;
  const key = activateKeyInput.value.trim();
  if (!key) return;
  activateSubmitButton.disabled = true;
  activateSubmitButton.textContent = "Verifying…";
  try {
    const response = await fetch("/api/activate", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ key }),
    });
    const data = await responseJson(response);
    activateDialog.close();
    updateAccountUi(data);
  } catch (error) {
    activateError.textContent = error instanceof Error ? error.message : "Could not verify licence key.";
    activateError.hidden = false;
  } finally {
    activateSubmitButton.disabled = false;
    activateSubmitButton.textContent = "Activate licence";
  }
});

signOutButton.addEventListener("click", async () => {
  await fetch("/api/logout", { method: "POST" }).catch(() => {});
  updateAccountUi(null);
});

projectForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const name = projectNameInput.value.trim();
  const syntax = syntaxInput.value;
  if (!name) return;
  if (!syntax.trim()) {
    projectsStatus.textContent = "Write some syntax in the editor first.";
    return;
  }
  saveProjectButton.disabled = true;
  try {
    const url = editingProjectId ? `/api/projects/${encodeURIComponent(editingProjectId)}` : "/api/projects";
    const method = editingProjectId ? "PUT" : "POST";
    await responseJson(
      await fetch(url, {
        method,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          name,
          syntax,
          datasetFilename: activeDataset ? activeDataset.filename : null,
        }),
      }),
    );
    projectsStatus.textContent = editingProjectId ? `Updated "${name}".` : `Saved "${name}".`;
    editingProjectId = null;
    projectNameInput.value = "";
    saveProjectButton.textContent = "Save syntax";
    resetProjectButton.hidden = true;
    await loadProjects();
  } catch (error) {
    projectsStatus.textContent = error instanceof Error ? error.message : "Could not save project.";
  } finally {
    saveProjectButton.disabled = false;
  }
});

resetProjectButton.addEventListener("click", () => {
  editingProjectId = null;
  projectNameInput.value = "";
  saveProjectButton.textContent = "Save syntax";
  resetProjectButton.hidden = true;
  projectsStatus.textContent = "";
});

seatForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  const email = seatEmailInput.value.trim();
  if (!email) return;
  addSeatButton.disabled = true;
  newSeatBanner.hidden = true;
  try {
    const seat = await responseJson(
      await fetch("/api/team/seats", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ email }),
      }),
    );
    seatEmailInput.value = "";
    newSeatKeyEl.textContent = seat.key;
    newSeatBanner.hidden = false;
    seatsStatus.textContent = `Issued seat key for ${seat.email}.`;
    await loadTeamSeats();
  } catch (error) {
    seatsStatus.textContent = error instanceof Error ? error.message : "Could not issue seat key.";
  } finally {
    addSeatButton.disabled = false;
  }
});

copyNewSeatButton.addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(newSeatKeyEl.textContent || "");
    seatsStatus.textContent = "New seat key copied.";
  } catch {
    seatsStatus.textContent = "Copy the key shown above.";
  }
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
    syntaxInput.value = SAMPLES[button.dataset.sample] || "";
    updateRunAvailability();
    syntaxInput.focus();
  });
}

// /?try=<preset>#workbench (linked from the guide pages): load the demo file and put
// the preset in the editor. Only known preset names are accepted, and nothing runs
// until the visitor presses Run.
async function applyTryPreset() {
  const name = new URLSearchParams(window.location.search).get("try");
  if (!name || !Object.prototype.hasOwnProperty.call(SAMPLES, name)) return;
  await loadDemo();
  syntaxInput.value = SAMPLES[name];
  updateRunAvailability();
  byId("workbench")?.scrollIntoView({ block: "start" });
}

runButton.addEventListener("click", runSyntax);
syntaxInput.addEventListener("input", updateRunAvailability);
syntaxInput.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
    event.preventDefault();
    runSyntax();
  }
});

tabFormatted.addEventListener("click", () => setOutputView("formatted"));
tabCsv.addEventListener("click", () => setOutputView("csv"));

downloadCsvButton.addEventListener("click", () => {
  if (outputCsv) downloadBlob(outputCsv, "text/csv;charset=utf-8", "stubhead-output.csv");
});
downloadHtmlButton.addEventListener("click", downloadHtml);
downloadXlsxButton.addEventListener("click", () => downloadBinaryExport("xlsx", downloadXlsxButton));
downloadSpvButton.addEventListener("click", () => downloadBinaryExport("spv", downloadSpvButton));
downloadPdfButton.addEventListener("click", () => downloadBinaryExport("pdf", downloadPdfButton));

void refreshAccount();
void applyTryPreset();
