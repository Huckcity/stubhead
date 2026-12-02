/* Stubhead Desktop frontend — communicates with Tauri v2 Rust backend. */

const SAMPLES = {
  descriptives: "DESCRIPTIVES VARIABLES=age income satisfaction.",
  frequencies: "FREQUENCIES VARIABLES=region satisfaction.",
  crosstabs: "CROSSTABS /TABLES=region BY satisfaction /STATISTICS=CHISQ.",
  ttest: "T-TEST VARIABLES=income /TESTVAL=65000.",
  regression: "REGRESSION /DEPENDENT=income /METHOD=ENTER age satisfaction.",
  ctables: "CTABLES /TABLE region [C] BY satisfaction [C][COUNT F40.0, ROWPCT.COUNT PCT40.1].",
  oneway: "ONEWAY income BY region /STATISTICS DESCRIPTIVES.",
  graph: "GRAPH /BAR(SIMPLE)=COUNT BY region.",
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

const state = {
  datasetPath: null, // null when demo or no file
  isDemo: false,
  hasDataset: false,
  mode: "empty", // "empty" | "dataset" | "spv"
  activeView: "formatted",
  lastRun: null,
  licence: null,
};

const el = (id) => document.getElementById(id);

function invoke(cmd, args = {}) {
  const tauri = window.__TAURI__;
  if (!tauri || !tauri.core || typeof tauri.core.invoke !== "function") {
    return Promise.reject({
      status: 500,
      code: "NO_TAURI",
      message: "Tauri IPC bridge unavailable outside the desktop shell.",
    });
  }
  return tauri.core.invoke(cmd, args);
}

function formatError(err) {
  if (!err) return { status: 500, code: "ERROR", message: "Unknown error" };
  if (typeof err === "string") return { status: 500, code: "ERROR", message: err };
  return {
    status: err.status || 500,
    code: err.code || "ERROR",
    message: err.message || JSON.stringify(err),
  };
}

function sanitizeNode(node, inSvg = false) {
  if (node.nodeType === Node.TEXT_NODE) {
    return document.createTextNode(node.nodeValue || "");
  }
  if (node.nodeType !== Node.ELEMENT_NODE) {
    return null;
  }
  const lower = node.tagName.toLowerCase();
  const isSvg = inSvg || lower === "svg";
  const allowedTags = isSvg ? SAFE_SVG_TAGS : SAFE_HTML_TAGS;
  if (!allowedTags.has(lower)) {
    return null;
  }
  const out = isSvg
    ? document.createElementNS(SVG_NS, SVG_TAG_CASE[lower] || lower)
    : document.createElement(lower);

  const allowedAttrs = isSvg ? SAFE_SVG_ATTRS : SAFE_HTML_ATTRS;
  for (const attr of Array.from(node.attributes)) {
    const key = attr.name.toLowerCase();
    if (!allowedAttrs.has(key)) continue;
    const targetName = isSvg ? SVG_ATTR_CASE[key] || key : key;
    out.setAttribute(targetName, attr.value);
  }
  for (const child of Array.from(node.childNodes)) {
    const clean = sanitizeNode(child, isSvg);
    if (clean) out.appendChild(clean);
  }
  return out;
}

function renderSafeHtml(container, html) {
  container.textContent = "";
  const parser = new DOMParser();
  const doc = parser.parseFromString(`<div>${html}</div>`, "text/html");
  const root = doc.body.firstElementChild;
  if (!root) return;
  for (const child of Array.from(root.childNodes)) {
    const clean = sanitizeNode(child, false);
    if (clean) container.appendChild(clean);
  }
}

function setSourceChip(text, kind = "") {
  const chip = el("source-status");
  chip.textContent = text;
  chip.className = "status-chip" + (kind ? ` status-${kind}` : "");
}

function updateButtons() {
  const syntax = el("syntax-editor").value.trim();
  const canRun = state.hasDataset && syntax.length > 0;
  el("btn-run").disabled = !canRun;

  const hasOutput = state.lastRun !== null || state.mode === "spv";
  el("tab-formatted").disabled = !hasOutput;
  el("tab-csv").disabled = !hasOutput;

  const canExport = state.hasDataset && syntax.length > 0;
  for (const btn of document.querySelectorAll("[data-export]")) {
    btn.disabled = !canExport;
  }
}

function renderDatasetInspection(info) {
  state.mode = "dataset";
  state.hasDataset = true;
  state.isDemo = Boolean(info.is_demo);
  state.datasetPath = info.source_path || null;

  el("dataset-summary").textContent = info.summary;
  setSourceChip(info.is_demo ? "DEMO READY" : "LOADED", "ready");
  el("source-empty").hidden = true;
  el("spv-detail").hidden = true;
  el("dataset-detail").hidden = false;
  el("source-error").hidden = true;

  el("dataset-file-name").textContent = info.file_name;
  el("dataset-case-count").textContent = `${info.n_cases.toLocaleString()} CASES`;
  if (info.file_label) {
    el("dataset-file-label").textContent = info.file_label;
    el("dataset-file-label").hidden = false;
  } else {
    el("dataset-file-label").hidden = true;
  }
  el("variable-count").textContent = `${info.n_vars} VARIABLES`;

  const list = el("variable-list");
  list.textContent = "";
  for (const v of info.variables) {
    const li = document.createElement("li");
    li.className = "variable-item";

    const top = document.createElement("div");
    top.className = "variable-topline";
    const serial = document.createElement("span");
    serial.className = "variable-serial";
    serial.textContent = String(v.index + 1).padStart(2, "0");
    const name = document.createElement("span");
    name.className = "variable-name";
    name.textContent = v.name;
    const type = document.createElement("span");
    type.className = "variable-type";
    type.textContent = v.format || v.var_type;
    top.append(serial, name, type);
    li.appendChild(top);

    if (v.label) {
      const lbl = document.createElement("p");
      lbl.className = "variable-label";
      lbl.textContent = v.label;
      li.appendChild(lbl);
    }

    const facts = document.createElement("div");
    facts.className = "variable-facts";
    const parts = [v.measure.toUpperCase(), v.var_type.toUpperCase()];
    if (v.value_labels_count > 0) parts.push(`${v.value_labels_count} VALUE LABELS`);
    if (v.missing) parts.push(`MISSING: ${v.missing}`);
    for (const p of parts) {
      const span = document.createElement("span");
      span.textContent = p;
      facts.appendChild(span);
    }
    li.appendChild(facts);
    list.appendChild(li);
  }

  // Data preview table
  el("preview-count").textContent = `${info.preview_rows.length} shown`;
  const wrap = el("preview-table-wrap");
  wrap.textContent = "";
  const table = document.createElement("table");
  table.className = "data-table";
  const thead = document.createElement("thead");
  const htr = document.createElement("tr");
  const idxTh = document.createElement("th");
  idxTh.textContent = "#";
  htr.appendChild(idxTh);
  for (const col of info.preview_columns) {
    const th = document.createElement("th");
    th.textContent = col;
    htr.appendChild(th);
  }
  thead.appendChild(htr);
  table.appendChild(thead);

  const tbody = document.createElement("tbody");
  info.preview_rows.forEach((row, rIdx) => {
    const tr = document.createElement("tr");
    const numTd = document.createElement("td");
    numTd.textContent = String(rIdx + 1);
    tr.appendChild(numTd);
    for (const cell of row) {
      const td = document.createElement("td");
      td.textContent = cell === null || cell === undefined ? "." : String(cell);
      tr.appendChild(td);
    }
    tbody.appendChild(tr);
  });
  table.appendChild(tbody);
  wrap.appendChild(table);

  updateButtons();
}

function renderSpvInspection(spv) {
  state.mode = "spv";
  state.hasDataset = false;
  state.datasetPath = null;
  state.isDemo = false;
  state.lastRun = null;

  el("dataset-summary").textContent = `${spv.file_name} — ${spv.tables_count} tables · ${spv.charts_count} charts`;
  setSourceChip("SPV ARCHIVE", "ready");
  el("source-empty").hidden = true;
  el("dataset-detail").hidden = true;
  el("spv-detail").hidden = false;
  el("source-error").hidden = true;

  el("spv-file-name").textContent = spv.file_name;
  el("spv-item-count").textContent = `${spv.tables_count}T / ${spv.charts_count}C`;

  const outline = el("spv-outline");
  outline.textContent = "";
  for (const t of spv.tables) {
    const li = document.createElement("li");
    li.className = "variable-item";
    li.innerHTML = `<div class="variable-topline"><span class="variable-serial">T${t.index + 1}</span><span class="variable-name"></span><span class="variable-type">${t.rows}×${t.columns}</span></div>`;
    li.querySelector(".variable-name").textContent = t.title || "(Untitled table)";
    outline.appendChild(li);
  }
  for (const c of spv.charts) {
    const li = document.createElement("li");
    li.className = "variable-item";
    li.innerHTML = `<div class="variable-topline"><span class="variable-serial">C${c.index + 1}</span><span class="variable-name"></span><span class="variable-type"></span></div>`;
    li.querySelector(".variable-name").textContent = c.title || "(Untitled chart)";
    li.querySelector(".variable-type").textContent = c.kind.toUpperCase();
    outline.appendChild(li);
  }

  el("output-empty").hidden = true;
  el("output-error").hidden = true;
  el("output-results").hidden = false;
  el("diagnostics-list").hidden = true;
  el("output-meta").textContent = `SPV preview · ${spv.tables_count} tables · ${spv.charts_count} charts`;
  renderSafeHtml(el("output-formatted-view"), spv.html);
  el("output-raw-csv").textContent = spv.csv;
  setActiveView("formatted");
  updateButtons();
}

function setActiveView(view) {
  state.activeView = view;
  const isFmt = view === "formatted";
  el("tab-formatted").classList.toggle("is-active", isFmt);
  el("tab-formatted").setAttribute("aria-selected", String(isFmt));
  el("tab-csv").classList.toggle("is-active", !isFmt);
  el("tab-csv").setAttribute("aria-selected", String(!isFmt));
  el("output-formatted-view").hidden = !isFmt;
  el("output-csv-view").hidden = isFmt;
}

function renderRunResult(res) {
  state.lastRun = res;
  el("output-empty").hidden = true;
  el("output-error").hidden = true;
  el("output-results").hidden = false;

  const modeTag = res.is_demo ? "demo dataset" : "local dataset";
  el("output-meta").textContent = `${res.tables_count} table${res.tables_count === 1 ? "" : "s"} · ${res.charts_count} chart${res.charts_count === 1 ? "" : "s"} · ${res.elapsed_ms} ms (${modeTag})`;

  const diagList = el("diagnostics-list");
  diagList.textContent = "";
  if (res.diagnostics && res.diagnostics.length > 0) {
    for (const d of res.diagnostics) {
      const li = document.createElement("li");
      li.textContent = `[${d.severity.toUpperCase()}] ${d.message}`;
      diagList.appendChild(li);
    }
    diagList.hidden = false;
  } else {
    diagList.hidden = true;
  }

  renderSafeHtml(el("output-formatted-view"), res.html);
  el("output-raw-csv").textContent = res.csv;
  setActiveView(state.activeView);
  updateButtons();
}

function showRunError(err) {
  const e = formatError(err);
  el("output-empty").hidden = true;
  el("output-results").hidden = true;
  el("output-error").hidden = false;
  el("output-error-title").textContent =
    e.status === 402
      ? "Offline licence required (402)"
      : e.status === 403
        ? "Command blocked (403)"
        : "Run did not complete";
  el("output-error-message").textContent = e.message;
  el("btn-error-activate").hidden = e.status !== 402;
}

function renderLicenceStatus(lic) {
  state.licence = lic;
  const badge = el("licence-badge");
  const label = el("licence-label");
  if (lic.licensed) {
    badge.textContent = (lic.tier || "PRO").toUpperCase();
    badge.classList.add("is-licensed");
    label.textContent = lic.email || "Licensed";
  } else {
    badge.textContent = lic.status === "expired" ? "EXPIRED" : "DEMO";
    badge.classList.remove("is-licensed");
    label.textContent = "Activate licence";
  }

  el("lic-status-val").textContent = lic.licensed
    ? `ACTIVE (${(lic.source || "file").toUpperCase()})`
    : lic.error
      ? `${lic.status.toUpperCase()} — ${lic.error}`
      : "UNLICENSED (DEMO MODE)";
  el("lic-tier-val").textContent = lic.tier
    ? `${lic.tier.toUpperCase()} · ${lic.seats || 1} seat(s)`
    : "Free demo only";
  el("lic-email-val").textContent = lic.email || "—";
  el("lic-expiry-val").textContent = lic.expiry || "—";
  el("lic-path-val").textContent = lic.path || "~/.config/stubhead/licence";
}

async function refreshLicence() {
  try {
    const lic = await invoke("cmd_licence_status");
    renderLicenceStatus(lic);
  } catch (err) {
    console.error("licence_status failed", err);
  }
}

async function loadDemo() {
  el("run-status").textContent = "Loading 500-case demo…";
  try {
    const info = await invoke("cmd_inspect_demo_dataset");
    renderDatasetInspection(info);
    el("run-status").textContent = "500-case demo ready.";
  } catch (err) {
    const e = formatError(err);
    el("source-error").textContent = e.message;
    el("source-error").hidden = false;
    setSourceChip("ERROR", "error");
    el("run-status").textContent = "";
  }
}

async function openLocalFile() {
  const dialog = window.__TAURI__ && window.__TAURI__.dialog;
  if (!dialog || typeof dialog.open !== "function") {
    el("source-error").textContent = "Native file dialog is only available inside Stubhead Desktop.";
    el("source-error").hidden = false;
    return;
  }
  const selected = await dialog.open({
    multiple: false,
    filters: [
      { name: "SPSS Data & Output", extensions: ["sav", "zsav", "por", "spv"] },
      { name: "All Files", extensions: ["*"] },
    ],
  });
  if (!selected || typeof selected !== "string") return;

  el("run-status").textContent = `Opening ${selected}…`;
  try {
    if (selected.toLowerCase().endsWith(".spv")) {
      const spv = await invoke("cmd_inspect_spv", { path: selected });
      renderSpvInspection(spv);
      el("run-status").textContent = "SPV archive loaded.";
    } else {
      const info = await invoke("cmd_inspect_dataset", { path: selected });
      renderDatasetInspection(info);
      el("run-status").textContent = "Dataset loaded.";
    }
  } catch (err) {
    const e = formatError(err);
    el("source-error").textContent = e.message;
    el("source-error").hidden = false;
    setSourceChip("ERROR", "error");
    el("run-status").textContent = "";
  }
}

async function runSyntax() {
  const syntax = el("syntax-editor").value;
  if (!state.hasDataset || !syntax.trim()) return;
  el("btn-run").disabled = true;
  el("run-status").textContent = "Running SPSS syntax locally…";
  try {
    const res = await invoke("cmd_run_syntax", {
      datasetPath: state.datasetPath,
      syntax,
      allowDemo: state.isDemo,
    });
    renderRunResult(res);
    el("run-status").textContent = `Completed in ${res.elapsed_ms} ms.`;
  } catch (err) {
    showRunError(err);
    el("run-status").textContent = "Run halted.";
  } finally {
    updateButtons();
  }
}

async function exportAs(format) {
  const syntax = el("syntax-editor").value;
  if (!state.hasDataset || !syntax.trim()) return;
  const dialog = window.__TAURI__ && window.__TAURI__.dialog;
  if (!dialog || typeof dialog.save !== "function") {
    el("run-status").textContent = "Native save dialog unavailable.";
    return;
  }
  const outPath = await dialog.save({
    defaultPath: `stubhead-output.${format}`,
    filters: [{ name: format.toUpperCase(), extensions: [format] }],
  });
  if (!outPath) return;

  el("run-status").textContent = `Exporting ${format.toUpperCase()}…`;
  try {
    const res = await invoke("cmd_export_output", {
      datasetPath: state.datasetPath,
      syntax,
      format,
      outPath,
    });
    el("run-status").textContent = `Saved ${res.format.toUpperCase()} (${res.bytes_written.toLocaleString()} bytes) to ${res.out_path}`;
  } catch (err) {
    showRunError(err);
    el("run-status").textContent = "Export failed.";
  }
}

function wireEvents() {
  el("btn-load-demo").addEventListener("click", loadDemo);
  el("btn-open-file").addEventListener("click", openLocalFile);
  el("btn-run").addEventListener("click", runSyntax);
  el("syntax-editor").addEventListener("input", updateButtons);
  el("syntax-editor").addEventListener("keydown", (ev) => {
    if ((ev.ctrlKey || ev.metaKey) && ev.key === "Enter") {
      ev.preventDefault();
      runSyntax();
    }
  });

  for (const btn of document.querySelectorAll("[data-sample]")) {
    btn.addEventListener("click", () => {
      el("syntax-editor").value = SAMPLES[btn.dataset.sample] || "";
      updateButtons();
      el("syntax-editor").focus();
    });
  }

  for (const btn of document.querySelectorAll("[data-export]")) {
    btn.addEventListener("click", () => exportAs(btn.dataset.export));
  }

  el("tab-formatted").addEventListener("click", () => setActiveView("formatted"));
  el("tab-csv").addEventListener("click", () => setActiveView("csv"));

  const dialog = el("licence-dialog");
  const openModal = () => {
    el("licence-feedback").textContent = "";
    refreshLicence();
    dialog.showModal();
  };
  el("btn-licence").addEventListener("click", openModal);
  el("btn-error-activate").addEventListener("click", openModal);
  el("btn-close-licence").addEventListener("click", () => dialog.close());

  el("btn-activate-key").addEventListener("click", async () => {
    const key = el("licence-key-input").value.trim();
    const fb = el("licence-feedback");
    fb.classList.remove("is-ok");
    if (!key) {
      fb.textContent = "Paste an SBH1 licence key first.";
      return;
    }
    try {
      const lic = await invoke("cmd_activate_licence", { key });
      renderLicenceStatus(lic);
      el("licence-key-input").value = "";
      fb.classList.add("is-ok");
      fb.textContent = `Activated ${lic.tier.toUpperCase()} licence for ${lic.email}.`;
    } catch (err) {
      fb.textContent = formatError(err).message;
    }
  });

  el("btn-clear-key").addEventListener("click", async () => {
    const fb = el("licence-feedback");
    fb.classList.remove("is-ok");
    try {
      const lic = await invoke("cmd_clear_licence");
      renderLicenceStatus(lic);
      fb.classList.add("is-ok");
      fb.textContent = "Removed saved licence file.";
    } catch (err) {
      fb.textContent = formatError(err).message;
    }
  });
}

document.addEventListener("DOMContentLoaded", () => {
  wireEvents();
  refreshLicence();
  loadDemo();
});
