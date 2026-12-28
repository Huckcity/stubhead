import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Public landing pages: routed, canonical, in the sitemap. The only third-party script allowed is
// the cookieless Cloudflare Web Analytics counter, and the privacy page must disclose it.
const PORT = 39173;
const base = `http://127.0.0.1:${PORT}`;
let proc: ReturnType<typeof Bun.spawn>;
let dir: string;

beforeAll(async () => {
  dir = mkdtempSync(join(tmpdir(), "stubhead-pages-"));
  proc = Bun.spawn(["bun", "server.ts"], {
    cwd: import.meta.dir,
    env: { PATH: process.env.PATH || "", HOME: dir, PORT: String(PORT), STUBHEAD_DATA_DIR: dir, STUBHEAD_BIN: "/bin/sh" },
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

test("open-sav-file page is served with its own canonical", async () => {
  for (const path of ["/open-sav-file", "/open-sav-file/"]) {
    const res = await fetch(`${base}${path}`);
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toContain("text/html");
    const html = await res.text();
    expect(html).toContain('<link rel="canonical" href="https://stubhead.com/open-sav-file">');
    expect(html).toContain('"@type": "FAQPage"');
  }
});

test("sitemap lists the open-sav-file page", async () => {
  const xml = await (await fetch(`${base}/sitemap.xml`)).text();
  expect(xml).toContain("<loc>https://stubhead.com/open-sav-file</loc>");
});

test("every public page footer links to open-sav-file", () => {
  const publicDir = join(import.meta.dir, "public");
  for (const name of ["index.html", "compare.html", "migrate.html", "download.html", "support.html", "open-sav-file.html"]) {
    expect(readFileSync(join(publicDir, name), "utf8")).toContain('href="/open-sav-file"');
  }
});

test("run-spss-syntax-online page is served with its own canonical and FAQ", async () => {
  for (const path of ["/run-spss-syntax-online", "/run-spss-syntax-online/"]) {
    const res = await fetch(`${base}${path}`);
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toContain("text/html");
    const html = await res.text();
    expect(html).toContain('<link rel="canonical" href="https://stubhead.com/run-spss-syntax-online">');
    expect(html).toContain('"@type": "FAQPage"');
    expect(html).toContain('<h1 id="run-title">Run SPSS syntax online</h1>');
  }
  const xml = await (await fetch(`${base}/sitemap.xml`)).text();
  expect(xml).toContain("<loc>https://stubhead.com/run-spss-syntax-online</loc>");
});

test("every public page footer links to run-spss-syntax-online", () => {
  const publicDir = join(import.meta.dir, "public");
  for (const name of ["index.html", "compare.html", "migrate.html", "download.html", "support.html", "open-sav-file.html", "run-spss-syntax-online.html"]) {
    expect(readFileSync(join(publicDir, name), "utf8")).toContain('href="/run-spss-syntax-online"');
  }
});

test("try-links on the syntax page name presets the workbench knows", () => {
  const publicDir = join(import.meta.dir, "public");
  const app = readFileSync(join(publicDir, "app.ts"), "utf8");
  const samples = app.match(/const SAMPLES = \{([\s\S]*?)\n\};/)?.[1] ?? "";
  const known = new Set([...samples.matchAll(/^  ([a-z]+):/gm)].map((m) => m[1]));
  const html = readFileSync(join(publicDir, "run-spss-syntax-online.html"), "utf8");
  const tries = [...html.matchAll(/href="\/\?try=([a-z]+)#workbench"/g)].map((m) => m[1]);
  expect(tries.length).toBeGreaterThan(0);
  for (const name of tries) expect(known.has(name)).toBe(true);
  const index = readFileSync(join(publicDir, "index.html"), "utf8");
  for (const name of ["inline", "recode"]) expect(index).toContain(`data-sample="${name}"`);
});

const BEACON_SRC = "https://static.cloudflareinsights.com/beacon.min.js";
const COUNTED_PAGES = ["index.html", "open-sav-file.html", "run-spss-syntax-online.html", "compare.html", "migrate.html", "download.html", "support.html"];

test("public pages load no third-party script except the cookieless counter", () => {
  const publicDir = join(import.meta.dir, "public");
  for (const name of readdirSync(publicDir).filter((f) => f.endsWith(".html"))) {
    const html = readFileSync(join(publicDir, name), "utf8");
    const external = [...html.matchAll(/<script[^>]*\ssrc="(https?:[^"]+)"/g)].map((m) => m[1]);
    for (const src of external) expect(src).toBe(BEACON_SRC);
    expect(html).not.toContain("googletagmanager");
    expect(html).not.toContain("google-analytics");
    expect(html).not.toMatch(/<iframe/i);
  }
});

test("every public landing page carries the counter", () => {
  const publicDir = join(import.meta.dir, "public");
  for (const name of COUNTED_PAGES) {
    const html = readFileSync(join(publicDir, name), "utf8");
    expect(html).toContain(`<script defer src="${BEACON_SRC}"`);
  }
});

test("privacy page discloses the counter and no longer promises 'no analytics'", async () => {
  const html = await (await fetch(`${base}/privacy`)).text();
  expect(html).toContain("Cloudflare Web Analytics");
  expect(html).toContain("cookieless");
  expect(html).toContain("no analytics cookies");
  expect(html).not.toContain("no analytics, no advertising trackers, no third-party embeds");
});

test("server-rendered pages (licence, resend, legal) never load the counter", async () => {
  // /thanks and /resend show licence keys and Stripe session ids; they are rendered in server.ts.
  expect(readFileSync(join(import.meta.dir, "server.ts"), "utf8")).not.toContain("cloudflareinsights");
  for (const path of ["/terms", "/privacy", "/refunds"]) {
    expect(await (await fetch(`${base}${path}`)).text()).not.toContain("cloudflareinsights");
  }
});

test("every public page footer links the partner programme (plain link, no script)", () => {
  const publicDir = join(import.meta.dir, "public");
  for (const name of readdirSync(publicDir).filter((f) => f.endsWith(".html"))) {
    const html = readFileSync(join(publicDir, name), "utf8");
    const footer = html.match(/<footer[\s\S]*?<\/footer>/)?.[0];
    if (!footer) continue;
    expect(footer).toContain('<a class="text-link" href="https://partners.algd.store/?p=stubhead">Partners</a>');
    expect(html).not.toContain('src="https://partners.algd.store');
  }
});
