import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Boots the real server twice: once with every readiness input present, once without the webhook secret.
type Booted = { proc: ReturnType<typeof Bun.spawn>; base: string; dir: string };
const booted: Booted[] = [];

async function boot(port: number, env: Record<string, string>): Promise<Booted> {
  const dir = mkdtempSync(join(tmpdir(), "stubhead-healthz-"));
  const proc = Bun.spawn(["bun", "server.ts"], {
    cwd: import.meta.dir,
    env: { PATH: process.env.PATH || "", HOME: dir, PORT: String(port), STUBHEAD_DATA_DIR: dir, ...env },
    stdout: "ignore",
    stderr: "ignore",
  });
  const base = `http://127.0.0.1:${port}`;
  for (let i = 0; i < 100; i++) {
    try {
      await fetch(`${base}/robots.txt`);
      break;
    } catch {
      await Bun.sleep(100);
    }
  }
  const b = { proc, base, dir };
  booted.push(b);
  return b;
}

let ready: Booted;
let unready: Booted;

beforeAll(async () => {
  const signing = join(mkdtempSync(join(tmpdir(), "stubhead-key-")), "k.pem");
  await Bun.write(signing, "placeholder");
  ready = await boot(39171, {
    STUBHEAD_BIN: "/bin/sh",
    STUBHEAD_STRIPE_WEBHOOK_SECRET: "whsec_test_placeholder",
    STUBHEAD_SIGNING_KEY_PATH: signing,
  });
  unready = await boot(39172, { STUBHEAD_BIN: "/bin/sh", STUBHEAD_SIGNING_KEY_PATH: signing });
});

afterAll(() => {
  for (const b of booted) {
    b.proc.kill();
    rmSync(b.dir, { recursive: true, force: true });
  }
});

test("healthz is 200 with booleans only when ready", async () => {
  const res = await fetch(`${ready.base}/healthz`);
  expect(res.status).toBe(200);
  expect(res.headers.get("cache-control")).toBe("no-store");
  const body = await res.json();
  expect(body).toMatchObject({ ok: true, live: false, db: true, engine: true, webhookSecret: true, signing: true });
  const text = JSON.stringify(body);
  expect(text).not.toContain("whsec_");
  expect(text).not.toContain("/");
});

test("api/health aliases healthz", async () => {
  const res = await fetch(`${ready.base}/api/health`);
  expect(res.status).toBe(200);
});

test("healthz is 503 when the webhook secret is missing", async () => {
  const res = await fetch(`${unready.base}/healthz`);
  expect(res.status).toBe(503);
  expect((await res.json()).webhookSecret).toBe(false);
});

test("robots and sitemap are served as text", async () => {
  const robots = await fetch(`${ready.base}/robots.txt`);
  expect(robots.headers.get("content-type")).toContain("text/plain");
  expect(await robots.text()).toContain("Sitemap: https://stubhead.com/sitemap.xml");
  const sitemap = await fetch(`${ready.base}/sitemap.xml`);
  expect(sitemap.headers.get("content-type")).toContain("application/xml");
  expect(await sitemap.text()).toContain("<loc>https://stubhead.com/compare</loc>");
});
