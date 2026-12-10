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

const BEACON_SRC = "https://static.cloudflareinsights.com/beacon.min.js";
const COUNTED_PAGES = ["index.html", "open-sav-file.html", "compare.html", "migrate.html", "download.html", "support.html"];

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
