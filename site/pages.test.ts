import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Public landing pages: routed, canonical, in the sitemap, and free of third-party analytics
// (the privacy policy promises "no analytics, no advertising trackers, no third-party embeds").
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

test("no public page loads third-party analytics", () => {
  const publicDir = join(import.meta.dir, "public");
  for (const name of readdirSync(publicDir).filter((f) => f.endsWith(".html"))) {
    const html = readFileSync(join(publicDir, name), "utf8");
    expect(html).not.toContain("cloudflareinsights");
    expect(html).not.toContain("googletagmanager");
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
