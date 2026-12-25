import { afterAll, beforeAll, expect, test } from "bun:test";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// The server hands every hosted script to `stubhead run --data` and keeps no word list of
// its own: an earlier copy refused any script containing FILE, GET, SAVE or HOST anywhere,
// so `SPLIT FILE` and a label like 'file a claim' never ran. A stub engine echoes the
// script back, or refuses HOST the way the real CLI words it.
const PORT = 39175;
const base = `http://127.0.0.1:${PORT}`;
let proc: ReturnType<typeof Bun.spawn>;
let dir: string;

const STUB = `#!/bin/sh
case "$1" in
  savdump)
    printf '{"n_cases":1,"file_label":"","variables":[{"name":"region","type":"numeric"}],"data":{"region":[1]}}'
    ;;
  run)
    if grep -q '^HOST' "$2"; then
      echo "stubhead: HOST is not available when a dataset is supplied with --data" >&2
      exit 1
    fi
    if grep -q '^BOMB' "$2"; then
      echo "memory allocation of 1572864000 bytes failed" >&2
      exit 134
    fi
    printf 'Table: echo\\n'
    printf 'limit %s\\n' "$(ulimit -v)"
    cat "$2"
    ;;
esac
`;

beforeAll(async () => {
  dir = mkdtempSync(join(tmpdir(), "stubhead-run-"));
  const bin = join(dir, "stubhead-stub");
  writeFileSync(bin, STUB);
  chmodSync(bin, 0o755);
  proc = Bun.spawn(["bun", "server.ts"], {
    cwd: import.meta.dir,
    env: { PATH: process.env.PATH || "", HOME: dir, PORT: String(PORT), STUBHEAD_DATA_DIR: dir, STUBHEAD_BIN: bin },
    stdout: "ignore",
    stderr: "ignore",
  });
  for (let i = 0; i < 100; i++) {
    try {
      await fetch(`${base}/robots.txt`);
      break;
    } catch {
      await Bun.sleep(100);
    }
  }
});

afterAll(() => {
  proc.kill();
  rmSync(dir, { recursive: true, force: true });
});

async function demoId(): Promise<string> {
  const res = await fetch(`${base}/api/demo`);
  expect(res.status).toBe(200);
  const body = (await res.json()) as { datasetId: string };
  return body.datasetId;
}

const ORDINARY = [
  "SORT CASES BY region.\nSPLIT FILE LAYERED BY region.\nDESCRIPTIVES VARIABLES=age.",
  "VARIABLE LABELS satisfaction 'Satisfaction after you file a claim'.",
  "VALUE LABELS region 1 'Get North'.",
  "COMPUTE save = income / 10.",
  "TITLE 'Host survey, wave 2'.",
];

test("ordinary syntax that mentions file words reaches the engine", async () => {
  const datasetId = await demoId();
  for (const syntax of ORDINARY) {
    const res = await fetch(`${base}/api/run`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ datasetId, syntax, format: "csv" }),
    });
    expect(res.status).toBe(200);
    const body = (await res.json()) as { csv: string; exitCode: number; stderr: string };
    expect(body.exitCode).toBe(0);
    expect(body.csv).toContain(syntax);
  }
});

test("exports pass the same syntax through", async () => {
  const datasetId = await demoId();
  for (const syntax of ORDINARY) {
    const res = await fetch(`${base}/api/export`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ datasetId, syntax, format: "csv" }),
    });
    expect(res.status).toBe(200);
    expect(await res.text()).toContain(syntax);
  }
});

test("the engine's refusal is worded for the browser", async () => {
  const datasetId = await demoId();
  const run = await fetch(`${base}/api/run`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ datasetId, syntax: "HOST COMMAND=['id'].", format: "csv" }),
  });
  const body = (await run.json()) as { exitCode: number; stderr: string };
  expect(body.exitCode).toBe(1);
  expect(body.stderr).toContain("HOST is not available in the hosted workbench");
  expect(body.stderr).not.toContain("--data");

  const exp = await fetch(`${base}/api/export`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ datasetId, syntax: "HOST COMMAND=['id'].", format: "xlsx" }),
  });
  expect(exp.status).toBe(422);
  const err = (await exp.json()) as { error: string };
  expect(err.error).toContain("HOST is not available in the hosted workbench");
});

test.skipIf(process.platform !== "linux")("the engine runs under a memory limit and says so when it hits it", async () => {
  const datasetId = await demoId();
  const run = async (syntax: string) => {
    const res = await fetch(`${base}/api/run`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ datasetId, syntax, format: "csv" }),
    });
    return (await res.json()) as { csv: string; exitCode: number; stderr: string };
  };
  expect((await run("LIST.")).csv).toContain("limit 786432");
  expect((await run("BOMB.")).stderr).toContain("needs more memory than the hosted workbench allows");
});
