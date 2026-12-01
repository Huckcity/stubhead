"use strict";

/** Parse RFC 4180-ish CSV into rows. */
function parseCsv(source) {
  const rows = [];
  let row = [];
  let field = "";
  let quoted = false;
  for (let i = 0; i < source.length; i += 1) {
    const ch = source[i];
    if (quoted) {
      if (ch === '"' && source[i + 1] === '"') {
        field += '"';
        i += 1;
      } else if (ch === '"') {
        quoted = false;
      } else {
        field += ch;
      }
    } else if (ch === '"') {
      quoted = true;
    } else if (ch === ",") {
      row.push(field);
      field = "";
    } else if (ch === "\n" || ch === "\r") {
      if (ch === "\r" && source[i + 1] === "\n") i += 1;
      row.push(field);
      field = "";
      if (row.some((value) => value !== "")) rows.push(row);
      row = [];
    } else {
      field += ch;
    }
  }
  if (field !== "" || row.length) {
    row.push(field);
    if (row.some((value) => value !== "")) rows.push(row);
  }
  return rows;
}

/** Split Stubhead CSV output (tables start with "Table: ") into tables. */
function tablesFromCsv(source) {
  const rows = parseCsv(source);
  if (!rows.length) return [];
  const hasTitles = rows.some((row) => row.length === 1 && row[0].startsWith("Table: "));
  if (!hasTitles) {
    return [{ title: "Output", headers: rows[0], rows: rows.slice(1) }];
  }
  const tables = [];
  let current = null;
  for (const row of rows) {
    if (row.length === 1 && row[0].startsWith("Table: ")) {
      if (current) tables.push(current);
      current = { title: row[0].slice("Table: ".length), headers: [], rows: [] };
    } else if (current && current.headers.length === 0) {
      current.headers = row.map((value, index) => (value === "" && index === 0 ? "Variable" : value));
    } else if (current) {
      current.rows.push(row);
    }
  }
  if (current) tables.push(current);
  return tables;
}

module.exports = { parseCsv, tablesFromCsv };
