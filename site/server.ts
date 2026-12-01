import { chmod, copyFile, mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import { createHmac, createPrivateKey, randomUUID, sign as signBytes, timingSafeEqual } from "node:crypto";
import { dirname, extname, join, resolve, sep } from "node:path";
import { homedir, tmpdir } from "node:os";

const SITE_DIR = import.meta.dir;
const PUBLIC_DIR = resolve(SITE_DIR, "public");
const DEMO_PATH = resolve(SITE_DIR, "demo", "demo.sav");
const STUBHEAD = resolve(SITE_DIR, "..", "target", "release", "stubhead");
const STRIPE_CLI = Bun.env.STRIPE_CLI_PATH || join(homedir(), ".local", "bin", "stripe");
const LICENCE_STORE_PATH = join(homedir(), ".local", "share", "stubhead", "issued-licences.json");
const DATASET_TTL_MS = 60 * 60 * 1000;
const MAX_UPLOAD_BYTES = 100 * 1024 * 1024;
const MAX_MULTIPART_OVERHEAD_BYTES = 1024 * 1024;
const MAX_SYNTAX_BYTES = 512 * 1024;
const MAX_CHILD_STDOUT_BYTES = 20 * 1024 * 1024;
const MAX_CHILD_STDERR_BYTES = 1024 * 1024;
const MAX_CONCURRENT_CHILDREN = 4;
const RATE_WINDOW_MS = 60_000;
const MAX_WEBHOOK_BYTES = 5 * 1024 * 1024;
const datasets = new Map<string, DatasetRecord>();
const rateBuckets = new Map<string, { startedAt: number; count: number }>();
const issuedLicences = new Map<string, StoredLicence>();
const licenceIssuance = new Map<string, Promise<StoredLicence>>();
const processedStripeEvents = new Set<string>();
const stripeEventTasks = new Map<string, Promise<string>>();
let activeCliProcesses = 0;

type Tier = "pro" | "team" | "site";
type Variable = {
  index: number;
  name: string;
  type: string;
  width?: number;
  label: string;
  format: string;
  measure: string;
  value_labels: Array<{ value: number | string; label: string }> | null;
};
type SavValue = number | string | null;
type DatasetSummary = {
  filename: string;
  file_label: string;
  n_cases: number;
  variables: Variable[];
  preview: { columns: string[]; rows: SavValue[][] };
};
type DatasetRecord = {
  id: string;
  directory: string;
  filename: string;
  expiresAt: number;
  isDemo: boolean;
  summary: DatasetSummary;
};
type StoredLicence = {
  sessionId: string;
  email: string;
  tier: Tier;
  key: string;
  expiresAt: number;
  subscriptionId?: string;
  customerId?: string;
};
type LicenceIssueOptions = {
  subscriptionId?: string;
  customerId?: string;
  renew?: boolean;
};
type LicencePayload = {
  email: string;
  exp: number;
  iat: number;
  order: string;
  product: "stubhead";
  seats: number;
  tier: Tier;
  v: 1;
};

const plans: Record<Tier, { priceId: string; paymentLinkId: string; paymentLink: string; name: string; price: string; seats: number; seatLabel: string }> = {
  pro: {
    priceId: Bun.env.STUBHEAD_PRICE_PRO || "price_1Uhzr4RCupACf0ZEfIdxmOML",
    paymentLinkId: Bun.env.STUBHEAD_PAYMENT_LINK_ID_PRO || "plink_1UhzrIRCupACf0ZE6IHVx6Ak",
    paymentLink: Bun.env.STUBHEAD_PAYMENT_LINK_PRO || "https://buy.stripe.com/test_eVq5kF1PH2IQ8h4aqI9Zm1k",
    name: "Pro",
    price: "£390 / year",
    seats: 1,
    seatLabel: "Per seat",
  },
  team: {
    priceId: Bun.env.STUBHEAD_PRICE_TEAM || "price_1UhzrARCupACf0ZEkruccuTN",
    paymentLinkId: Bun.env.STUBHEAD_PAYMENT_LINK_ID_TEAM || "plink_1UhzrJRCupACf0ZES83j5P0w",
    paymentLink: Bun.env.STUBHEAD_PAYMENT_LINK_TEAM || "https://buy.stripe.com/test_7sY00l51TabigNAbuM9Zm1l",
    name: "Team",
    price: "£1,500 / year",
    seats: 5,
    seatLabel: "5 seats",
  },
  site: {
    priceId: Bun.env.STUBHEAD_PRICE_SITE || "price_1UhzrBRCupACf0ZE8ZKwwEl6",
    paymentLinkId: Bun.env.STUBHEAD_PAYMENT_LINK_ID_SITE || "plink_1UhzrJRCupACf0ZEKEW8WuU4",
    paymentLink: Bun.env.STUBHEAD_PAYMENT_LINK_SITE || "https://buy.stripe.com/test_fZu6oJcul4QY7d02Yg9Zm1m",
    name: "Site",
    price: "£4,900 / year",
    seats: 0,
    seatLabel: "Unlimited internal seats",
  },
};

function validatePlanConfiguration(): void {
  const deployed = Boolean(Bun.env.FLY_APP_NAME) || Bun.env.NODE_ENV === "production";
  const priceIds = new Set<string>();
  const paymentLinkIds = new Set<string>();
  for (const tier of ["pro", "team", "site"] as const) {
    const suffix = tier.toUpperCase();
    const envValues = [Bun.env[`STUBHEAD_PRICE_${suffix}`], Bun.env[`STUBHEAD_PAYMENT_LINK_ID_${suffix}`], Bun.env[`STUBHEAD_PAYMENT_LINK_${suffix}`]];
    if ((deployed || envValues.some(Boolean)) && envValues.some((value) => !value)) {
      throw new Error(`Stripe ${tier} plan needs matching price, payment-link id, and payment-link URL environment values.`);
    }
    const plan = plans[tier];
    if (!/^price_[A-Za-z0-9]+$/.test(plan.priceId) || !/^plink_[A-Za-z0-9]+$/.test(plan.paymentLinkId)) {
      throw new Error(`Stripe ${tier} plan has an invalid price or payment-link id.`);
    }
    const link = new URL(plan.paymentLink);
    if (link.protocol !== "https:" || link.hostname !== "buy.stripe.com") throw new Error(`Stripe ${tier} plan must use a fixed buy.stripe.com link.`);
    if (priceIds.has(plan.priceId) || paymentLinkIds.has(plan.paymentLinkId)) throw new Error("Stripe plan ids must map to exactly one tier.");
    priceIds.add(plan.priceId);
    paymentLinkIds.add(plan.paymentLinkId);
    if (checkoutTierForPrice(plan.priceId) !== tier || tierForPaymentLink(plan.paymentLinkId) !== tier) {
      throw new Error(`Stripe ${tier} plan has no unique price-to-link mapping.`);
    }
  }
  if (deployed && (!Bun.env.STUBHEAD_STRIPE_WEBHOOK_SECRET || (!Bun.env.STUBHEAD_SIGNING_KEY_PEM && !Bun.env.STUBHEAD_SIGNING_KEY_PATH))) {
    throw new Error("Fly requires the Stripe webhook secret and a licence signing key.");
  }
}

function isObject(value: unknown): value is object {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function json(data: unknown, status = 200): Response {
  return Response.json(data, { status, headers: { "Cache-Control": "no-store" } });
}

function rateAllowed(ip: string, route: string, limit: number): boolean {
  const key = `${ip}:${route}`;
  const now = Date.now();
  const current = rateBuckets.get(key);
  if (!current || now - current.startedAt >= RATE_WINDOW_MS) {
    rateBuckets.set(key, { startedAt: now, count: 1 });
    return true;
  }
  if (current.count >= limit) return false;
  current.count += 1;
  return true;
}

async function readBodyCapped(stream: ReadableStream<Uint8Array> | null, maxBytes: number): Promise<Uint8Array | null> {
  if (!stream) return new Uint8Array();
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  while (true) {
    const { value, done } = await reader.read();
    if (done) break;
    if (total + value.byteLength > maxBytes) {
      await reader.cancel().catch(() => {});
      return null;
    }
    total += value.byteLength;
    chunks.push(value);
  }
  const body = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    body.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return body;
}

async function readStreamCapped(stream: ReadableStream<Uint8Array>, maxBytes: number, kill: () => void): Promise<string> {
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  while (true) {
    const { value, done } = await reader.read();
    if (done) break;
    if (total + value.byteLength > maxBytes) {
      kill();
      await reader.cancel().catch(() => {});
      throw new Error("CLI_OUTPUT_LIMIT");
    }
    total += value.byteLength;
    chunks.push(value);
  }
  const output = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    output.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return new TextDecoder().decode(output);
}

async function removeDataset(id: string): Promise<void> {
  const entry = datasets.get(id);
  if (!entry) return;
  datasets.delete(id);
  await rm(entry.directory, { recursive: true, force: true }).catch(() => {});
}

async function runStubhead(args: string[], cwd: string, timeoutMs = 30_000) {
  if (activeCliProcesses >= MAX_CONCURRENT_CHILDREN) throw new Error("CLI_CONCURRENCY_LIMIT");
  activeCliProcesses += 1;
  try {
    const child = Bun.spawn([STUBHEAD, ...args], {
      cwd,
      env: { PATH: process.env.PATH || "" },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    const output = Promise.all([
      readStreamCapped(child.stdout, MAX_CHILD_STDOUT_BYTES, () => child.kill()),
      readStreamCapped(child.stderr, MAX_CHILD_STDERR_BYTES, () => child.kill()),
      child.exited,
    ]);
    const { promise: timed, reject: rejectTimeout } = Promise.withResolvers<never>();
    const timeout = setTimeout(() => {
      child.kill();
      rejectTimeout(new Error("STUBHEAD_TIMEOUT"));
    }, timeoutMs);
    try {
      const [stdout, stderr, exitCode] = await Promise.race([output, timed]);
      return { stdout, stderr, exitCode };
    } finally {
      clearTimeout(timeout);
    }
  } finally {
    activeCliProcesses -= 1;
  }
}

function readVariable(value: unknown, fallbackIndex: number): Variable | null {
  if (!isObject(value) || !("name" in value) || typeof value.name !== "string") return null;
  let valueLabels: Variable["value_labels"] = null;
  if ("value_labels" in value && Array.isArray(value.value_labels)) {
    const entries: unknown[] = value.value_labels;
    valueLabels = entries.flatMap((entry) => {
      if (!isObject(entry) || !("value" in entry) || !("label" in entry)) return [];
      if ((typeof entry.value !== "number" && typeof entry.value !== "string") || typeof entry.label !== "string") return [];
      return [{ value: entry.value, label: entry.label }];
    });
  }
  return {
    index: "index" in value && typeof value.index === "number" ? value.index : fallbackIndex,
    name: value.name,
    type: "type" in value && typeof value.type === "string" ? value.type : "unknown",
    ...( "width" in value && typeof value.width === "number" ? { width: value.width } : {}),
    label: "label" in value && typeof value.label === "string" ? value.label : "",
    format: "format" in value && typeof value.format === "string" ? value.format : "",
    measure: "measure" in value && typeof value.measure === "string" ? value.measure : "unknown",
    value_labels: valueLabels,
  };
}

function readSavDump(value: unknown): { nCases: number; variables: Variable[]; data: object; fileLabel: string } {
  if (!isObject(value) || !("n_cases" in value) || typeof value.n_cases !== "number" || !Number.isSafeInteger(value.n_cases) || value.n_cases < 0) {
    throw new Error("Stubhead returned an unreadable dataset description.");
  }
  if (!("variables" in value) || !Array.isArray(value.variables) || !("data" in value) || !isObject(value.data)) {
    throw new Error("Stubhead returned an unreadable dataset description.");
  }
  const rawVariables: unknown[] = value.variables;
  const variables = rawVariables.flatMap((candidate, index) => {
    const variable = readVariable(candidate, index);
    return variable ? [variable] : [];
  });
  return {
    nCases: value.n_cases,
    variables,
    data: value.data,
    fileLabel: "file_label" in value && typeof value.file_label === "string" ? value.file_label : "",
  };
}

async function inspectPath(directory: string, datasetPath: string, filename: string, isDemo: boolean): Promise<DatasetRecord> {
  const result = await runStubhead(["savdump", datasetPath], directory);
  if (result.exitCode !== 0) throw new Error(result.stderr.trim() || "Stubhead could not read this file.");

  let parsed: unknown;
  try {
    parsed = JSON.parse(result.stdout);
  } catch {
    throw new Error("Stubhead returned an unreadable dataset description.");
  }
  const dump = readSavDump(parsed);
  const rowCount = Math.min(200, dump.nCases);
  const rows = Array.from({ length: rowCount }, (_, rowIndex) =>
    dump.variables.map((variable) => {
      const values = Reflect.get(dump.data, variable.name);
      if (!Array.isArray(values)) return null;
      const cell: unknown = values[rowIndex];
      return typeof cell === "number" || typeof cell === "string" ? cell : null;
    }),
  );
  return {
    id: randomUUID(),
    directory,
    filename,
    expiresAt: Date.now() + DATASET_TTL_MS,
    isDemo,
    summary: {
      filename,
      file_label: dump.fileLabel,
      n_cases: dump.nCases,
      variables: dump.variables,
      preview: { columns: dump.variables.map((variable) => variable.name), rows },
    },
  };
}

async function inspectUpload(request: Request): Promise<Response> {
  const contentType = request.headers.get("content-type") || "";
  const contentLength = Number(request.headers.get("content-length") || 0);
  const maxRequestBytes = MAX_UPLOAD_BYTES + MAX_MULTIPART_OVERHEAD_BYTES;
  if (!contentType.toLowerCase().startsWith("multipart/form-data;") || contentLength > maxRequestBytes) {
    return json({ error: "Choose a valid .sav or .zsav file under 100 MB." }, contentLength > maxRequestBytes ? 413 : 400);
  }
  const body = await readBodyCapped(request.body, maxRequestBytes);
  if (!body) return json({ error: "Upload exceeds the 100 MB limit." }, 413);

  let form: FormData;
  try {
    form = await new Request(request.url, { method: "POST", headers: { "content-type": contentType }, body }).formData();
  } catch {
    return json({ error: "Choose a valid .sav or .zsav file to inspect." }, 400);
  }
  const upload = form.get("file");
  if (!(upload instanceof File)) return json({ error: "Choose a .sav or .zsav file to inspect." }, 400);
  if (!upload.name || upload.name.includes("/") || upload.name.includes("\\") || upload.name === "." || upload.name === "..") {
    return json({ error: "File paths are not accepted. Choose a file from your device." }, 400);
  }
  const extension = extname(upload.name).toLowerCase();
  if (extension !== ".sav" && extension !== ".zsav") return json({ error: "Only .sav and .zsav files are supported." }, 415);
  if (upload.size < 1) return json({ error: "This file is empty." }, 400);
  if (upload.size > MAX_UPLOAD_BYTES) return json({ error: "Upload exceeds the 100 MB limit." }, 413);

  const directory = await mkdtemp(join(tmpdir(), "stubhead-"));
  await chmod(directory, 0o700);
  const datasetPath = join(directory, "dataset.sav");
  try {
    await Bun.write(datasetPath, upload);
    const record = await inspectPath(directory, datasetPath, upload.name, false);
    datasets.set(record.id, record);
    return json({ datasetId: record.id, ...record.summary });
  } catch (error) {
    await rm(directory, { recursive: true, force: true });
    const message = error instanceof Error ? error.message : "Dataset inspection failed.";
    if (message === "STUBHEAD_TIMEOUT") return json({ error: "Inspection took longer than 30 seconds." }, 504);
    if (message === "CLI_OUTPUT_LIMIT") return json({ error: "Inspection output exceeded the 20 MB safety limit." }, 413);
    if (message === "CLI_CONCURRENCY_LIMIT") return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
    return json({ error: message }, 422);
  }
}

async function loadDemo(): Promise<Response> {
  const directory = await mkdtemp(join(tmpdir(), "stubhead-"));
  await chmod(directory, 0o700);
  const datasetPath = join(directory, "dataset.sav");
  try {
    await copyFile(DEMO_PATH, datasetPath);
    const record = await inspectPath(directory, datasetPath, "stubhead-survey-demo.sav", true);
    datasets.set(record.id, record);
    return json({ datasetId: record.id, ...record.summary });
  } catch (error) {
    await rm(directory, { recursive: true, force: true });
    const message = error instanceof Error ? error.message : "The demo dataset could not be loaded.";
    if (message === "STUBHEAD_TIMEOUT") return json({ error: "Demo inspection took longer than 30 seconds." }, 504);
    if (message === "CLI_OUTPUT_LIMIT") return json({ error: "Demo inspection output exceeded the 20 MB safety limit." }, 413);
    if (message === "CLI_CONCURRENCY_LIMIT") return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
    return json({ error: "The demo dataset could not be loaded." }, 500);
  }
}


function readCookie(request: Request, name: string): string | null {
  for (const part of (request.headers.get("cookie") || "").split(";")) {
    const separator = part.indexOf("=");
    if (separator < 0 || part.slice(0, separator).trim() !== name) continue;
    try {
      return decodeURIComponent(part.slice(separator + 1).trim());
    } catch {
      return null;
    }
  }
  return null;
}

async function verifyLicence(key: string): Promise<boolean> {
  if (key.length > 10_000) return false;
  const result = await runStubhead(["licence", "verify", key], SITE_DIR, 15_000);
  return result.exitCode === 0;
}

async function runSyntax(request: Request): Promise<Response> {
  const maxBodyBytes = MAX_SYNTAX_BYTES + 64 * 1024;
  const contentLength = Number(request.headers.get("content-length") || 0);
  if (contentLength > maxBodyBytes) return json({ error: "Syntax is limited to 512 KB." }, 413);
  const rawBody = await readBodyCapped(request.body, maxBodyBytes);
  if (!rawBody) return json({ error: "Syntax is limited to 512 KB." }, 413);

  let payload: unknown;
  try {
    payload = JSON.parse(new TextDecoder().decode(rawBody));
  } catch {
    return json({ error: "Request body must be JSON." }, 400);
  }
  if (!isObject(payload) || !("datasetId" in payload) || typeof payload.datasetId !== "string" || !("syntax" in payload) || typeof payload.syntax !== "string") {
    return json({ error: "A datasetId and syntax string are required." }, 400);
  }
  const datasetId = payload.datasetId;
  const userSyntax = payload.syntax;
  if (new TextEncoder().encode(userSyntax).byteLength > MAX_SYNTAX_BYTES) return json({ error: "Syntax is limited to 512 KB." }, 413);
  const record = datasets.get(datasetId);
  if (!record || record.expiresAt <= Date.now()) {
    if (record) await removeDataset(record.id);
    return json({ error: "This dataset has expired. Load it again to continue." }, 404);
  }

  if (!record.isDemo) {
    const key = readCookie(request, "sh_licence");
    let validLicence = false;
    if (key) {
      try {
        validLicence = await verifyLicence(key);
      } catch (error) {
        if (error instanceof Error && error.message === "CLI_CONCURRENCY_LIMIT") {
          return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
        }
        return json({ error: "Licence verification is temporarily unavailable." }, 503);
      }
    }
    if (!validLicence) {
      return json({ error: "A valid licence is required to run syntax on an uploaded dataset.", code: "LICENCE_REQUIRED" }, 402);
    }
  }

  const syntaxPath = join(record.directory, "script.sps");
  await Bun.write(syntaxPath, userSyntax);
  try {
    const result = await runStubhead(["run", syntaxPath, "--data", join(record.directory, "dataset.sav")], record.directory);
    return json({ csv: result.stdout, exitCode: result.exitCode, stderr: result.stderr });
  } catch (error) {
    if (error instanceof Error && error.message === "STUBHEAD_TIMEOUT") {
      return json({ csv: "", exitCode: null, stderr: "Run exceeded the 30-second time limit." });
    }
    if (error instanceof Error && error.message === "CLI_OUTPUT_LIMIT") return json({ error: "Analysis output exceeded the 20 MB safety limit." }, 413);
    if (error instanceof Error && error.message === "CLI_CONCURRENCY_LIMIT") return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
    return json({ error: "Stubhead could not start the analysis." }, 500);
  }
}

function isTier(value: unknown): value is Tier {
  return value === "pro" || value === "team" || value === "site";
}

function checkoutRedirect(request: Request, ip: string): Response {
  if (!rateAllowed(ip, "checkout", 20)) return new Response("Too many checkout requests. Try again in a minute.", { status: 429 });
  const requestedTier = new URL(request.url).searchParams.get("tier");
  if (!isTier(requestedTier)) return new Response("Choose a valid plan from the pricing table.", { status: 400 });
  return new Response(null, {
    status: 303,
    headers: { Location: plans[requestedTier].paymentLink, "Cache-Control": "no-store" },
  });
}

async function runStripe(args: string[], timeoutMs = 30_000) {
  if (activeCliProcesses >= MAX_CONCURRENT_CHILDREN) throw new Error("CLI_CONCURRENCY_LIMIT");
  activeCliProcesses += 1;
  try {
    const child = Bun.spawn([STRIPE_CLI, ...args], {
      cwd: SITE_DIR,
      env: {
        PATH: process.env.PATH || "",
        HOME: homedir(),
        XDG_CONFIG_HOME: process.env.XDG_CONFIG_HOME || join(homedir(), ".config"),
      },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    const output = Promise.all([
      readStreamCapped(child.stdout, MAX_CHILD_STDOUT_BYTES, () => child.kill()),
      readStreamCapped(child.stderr, MAX_CHILD_STDERR_BYTES, () => child.kill()),
      child.exited,
    ]);
    const { promise: timed, reject: rejectTimeout } = Promise.withResolvers<never>();
    const timeout = setTimeout(() => {
      child.kill();
      rejectTimeout(new Error("STRIPE_TIMEOUT"));
    }, timeoutMs);
    try {
      const [stdout, stderr, exitCode] = await Promise.race([output, timed]);
      return { stdout, stderr, exitCode };
    } finally {
      clearTimeout(timeout);
    }
  } finally {
    activeCliProcesses -= 1;
  }
}

function checkoutTierForPrice(priceId: string): Tier | null {
  for (const tier of ["pro", "team", "site"] as const) {
    if (plans[tier].priceId === priceId) return tier;
  }
  return null;
}
function stripeReference(value: unknown): string | null {
  if (typeof value === "string") return value;
  if (isObject(value) && "id" in value && typeof value.id === "string") return value.id;
  return null;
}

function tierForPaymentLink(paymentLinkId: string): Tier | null {
  for (const tier of ["pro", "team", "site"] as const) {
    if (plans[tier].paymentLinkId === paymentLinkId) return tier;
  }
  return null;
}

function tierFromCheckoutSession(session: object): Tier | null {
  if ("line_items" in session) {
    if (!isObject(session.line_items) || !("data" in session.line_items) || !Array.isArray(session.line_items.data)) return null;
    const items: unknown[] = session.line_items.data;
    if (items.length !== 1 || !isObject(items[0]) || !("quantity" in items[0]) || items[0].quantity !== 1 || !("price" in items[0])) return null;
    const priceId = stripeReference(items[0].price);
    return priceId ? checkoutTierForPrice(priceId) : null;
  }
  if ("payment_link" in session && typeof session.payment_link === "string") return tierForPaymentLink(session.payment_link);
  return null;
}

function emailFromStripeObject(value: object): string | null {
  let email: unknown;
  if ("customer_details" in value && isObject(value.customer_details) && "email" in value.customer_details) email = value.customer_details.email;
  if (typeof email !== "string" && "customer_email" in value) email = value.customer_email;
  if (typeof email !== "string" || email.length > 320 || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) return null;
  return email.trim();
}

function paidCheckout(session: object): boolean {
  return "payment_status" in session && session.payment_status === "paid";
}

function tierFromInvoice(invoice: object): Tier | null {
  if (!("lines" in invoice) || !isObject(invoice.lines) || !("data" in invoice.lines) || !Array.isArray(invoice.lines.data)) return null;
  if ("has_more" in invoice.lines && invoice.lines.has_more === true) return null;
  const lines: unknown[] = invoice.lines.data;
  const tiers = new Set<Tier>();
  for (const line of lines) {
    if (!isObject(line)) return null;
    let priceId: string | null = "price" in line ? stripeReference(line.price) : null;
    if (!priceId && "pricing" in line && isObject(line.pricing) && "price_details" in line.pricing && isObject(line.pricing.price_details) && "price" in line.pricing.price_details) {
      priceId = stripeReference(line.pricing.price_details.price);
    }
    if (!priceId) return null;
    const tier = checkoutTierForPrice(priceId);
    if (!tier) return null;
    tiers.add(tier);
  }
  return tiers.size === 1 ? [...tiers][0] : null;
}

function invoiceSubscriptionId(invoice: object): string | null {
  if ("subscription" in invoice) return stripeReference(invoice.subscription);
  if ("parent" in invoice && isObject(invoice.parent) && "subscription_details" in invoice.parent && isObject(invoice.parent.subscription_details) && "subscription" in invoice.parent.subscription_details) {
    return stripeReference(invoice.parent.subscription_details.subscription);
  }
  return null;
}

async function verifiedPurchase(sessionId: string): Promise<{ email: string; tier: Tier } | null> {
  const result = await runStripe(["checkout", "sessions", "retrieve", sessionId, "--expand", "line_items"]);
  if (result.exitCode !== 0) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(result.stdout);
  } catch {
    return null;
  }
  if (!isObject(parsed)) return null;
  const paid = "payment_status" in parsed && parsed.payment_status === "paid";
  if (!paid || !("line_items" in parsed) || !isObject(parsed.line_items) || !("data" in parsed.line_items) || !Array.isArray(parsed.line_items.data)) return null;
  const items: unknown[] = parsed.line_items.data;
  if (items.length !== 1 || !isObject(items[0]) || !("price" in items[0]) || !isObject(items[0].price) || !("id" in items[0].price) || typeof items[0].price.id !== "string") return null;
  if (!("quantity" in items[0]) || items[0].quantity !== 1) return null;
  const tier = checkoutTierForPrice(items[0].price.id);
  if (!tier) return null;

  let email: unknown;
  if ("customer_details" in parsed && isObject(parsed.customer_details) && "email" in parsed.customer_details) email = parsed.customer_details.email;
  if (typeof email !== "string" && "customer_email" in parsed) email = parsed.customer_email;
  if (typeof email !== "string" || email.length > 320 || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) return null;
  return { email: email.trim(), tier };
}

function licenceIndex(sessionId: string, email: string): string {
  return `${sessionId}\0${email.toLowerCase()}`;
}

async function persistLicences(): Promise<void> {
  const directory = dirname(LICENCE_STORE_PATH);
  const temporaryPath = `${LICENCE_STORE_PATH}.${randomUUID()}.tmp`;
  await mkdir(directory, { recursive: true, mode: 0o700 });
  await chmod(directory, 0o700);
  try {
    await Bun.write(temporaryPath, JSON.stringify({ licences: [...issuedLicences.values()], processedEventIds: [...processedStripeEvents] }));
    await chmod(temporaryPath, 0o600);
    await rename(temporaryPath, LICENCE_STORE_PATH);
    await chmod(LICENCE_STORE_PATH, 0o600);
  } finally {
    await rm(temporaryPath, { force: true });
  }
}

async function loadLicences(): Promise<void> {
  const file = Bun.file(LICENCE_STORE_PATH);
  if (!(await file.exists())) return;
  const parsed: unknown = await file.json();
  let records: unknown[];
  if (Array.isArray(parsed)) {
    records = parsed;
  } else if (isObject(parsed) && "licences" in parsed && Array.isArray(parsed.licences)) {
    records = parsed.licences;
    if ("processedEventIds" in parsed && Array.isArray(parsed.processedEventIds)) {
      for (const eventId of parsed.processedEventIds as unknown[]) {
        if (typeof eventId === "string") processedStripeEvents.add(eventId);
      }
    }
  } else {
    throw new Error("Issued licence store has an invalid shape.");
  }
  for (const value of records) {
    if (!isObject(value) || !("sessionId" in value) || typeof value.sessionId !== "string" || !("email" in value) || typeof value.email !== "string" || !("tier" in value) || !isTier(value.tier) || !("key" in value) || typeof value.key !== "string" || !("expiresAt" in value) || typeof value.expiresAt !== "number") {
      throw new Error("Issued licence store contains an invalid record.");
    }
    const subscriptionId = "subscriptionId" in value ? value.subscriptionId : undefined;
    const customerId = "customerId" in value ? value.customerId : undefined;
    if ((subscriptionId !== undefined && typeof subscriptionId !== "string") || (customerId !== undefined && typeof customerId !== "string")) {
      throw new Error("Issued licence store contains an invalid Stripe reference.");
    }
    issuedLicences.set(licenceIndex(value.sessionId, value.email), {
      sessionId: value.sessionId,
      email: value.email,
      tier: value.tier,
      key: value.key,
      expiresAt: value.expiresAt,
      ...(typeof subscriptionId === "string" ? { subscriptionId } : {}),
      ...(typeof customerId === "string" ? { customerId } : {}),
    });
  }
}

async function createLicence(sessionId: string, email: string, tier: Tier, options: LicenceIssueOptions = {}): Promise<StoredLicence> {
  const index = licenceIndex(sessionId, email);
  const existing = issuedLicences.get(index);
  if (existing && !options.renew) {
    const updated = {
      ...existing,
      ...(options.subscriptionId ? { subscriptionId: options.subscriptionId } : {}),
      ...(options.customerId ? { customerId: options.customerId } : {}),
    };
    if (updated.subscriptionId !== existing.subscriptionId || updated.customerId !== existing.customerId) {
      issuedLicences.set(index, updated);
      await persistLicences();
    }
    return updated;
  }
  const pending = licenceIssuance.get(index);
  if (pending) {
    await pending;
    if (!options.renew) return issuedLicences.get(index) || pending;
    return createLicence(sessionId, email, tier, options);
  }
  const operation = (async () => {
    const previous = issuedLicences.get(index);
    if (previous && !options.renew) return previous;
    const iat = Math.floor(Date.now() / 1000);
    const payload: LicencePayload = {
      email,
      exp: iat + 366 * 24 * 60 * 60,
      iat,
      order: sessionId,
      product: "stubhead",
      seats: plans[tier].seats,
      tier,
      v: 1,
    };
    const payloadJson = JSON.stringify(payload);
    const keyPath = Bun.env.STUBHEAD_SIGNING_KEY_PATH || join(homedir(), ".config", "stubhead", "licence-signing.pem");
    const privateKeyPem = Bun.env.STUBHEAD_SIGNING_KEY_PEM || await Bun.file(keyPath).text();
    const privateKey = createPrivateKey(privateKeyPem);
    const signature = signBytes(null, Buffer.from(payloadJson, "utf8"), privateKey).toString("base64url");
    const key = `SBH1.${Buffer.from(payloadJson, "utf8").toString("base64url")}.${signature}`;
    const verified = await runStubhead(["licence", "verify", key], SITE_DIR, 15_000);
    if (verified.exitCode !== 0) throw new Error("The issued key failed Stubhead verification.");
    const record: StoredLicence = {
      sessionId,
      email,
      tier,
      key,
      expiresAt: payload.exp,
      ...(options.subscriptionId ? { subscriptionId: options.subscriptionId } : previous?.subscriptionId ? { subscriptionId: previous.subscriptionId } : {}),
      ...(options.customerId ? { customerId: options.customerId } : previous?.customerId ? { customerId: previous.customerId } : {}),
    };
    issuedLicences.set(index, record);
    await persistLicences();
    return record;
  })();
  licenceIssuance.set(index, operation);
  try {
    return await operation;
  } finally {
    licenceIssuance.delete(index);
  }
}


async function pause(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  setTimeout(resolve, ms);
  await promise;
}

function verifyStripeSignature(rawBody: Buffer, header: string | null, secret: string): boolean {
  if (!header) return false;
  const fields = header.split(",").map((field) => field.trim());
  const timestampText = fields.find((field) => field.startsWith("t="))?.slice(2);
  if (!timestampText || !/^\d+$/.test(timestampText)) return false;
  const timestamp = Number(timestampText);
  if (!Number.isSafeInteger(timestamp) || Math.abs(Math.floor(Date.now() / 1000) - timestamp) > 300) return false;
  const expected = createHmac("sha256", secret).update(`${timestampText}.`).update(rawBody).digest();
  let valid = false;
  for (const field of fields) {
    if (!field.startsWith("v1=")) continue;
    const signature = field.slice(3);
    if (!/^[\da-f]{64}$/i.test(signature)) continue;
    const supplied = Buffer.from(signature, "hex");
    if (supplied.length === expected.length) valid = timingSafeEqual(expected, supplied) || valid;
  }
  return valid;
}

async function processStripeEvent(eventId: string, eventType: string, data: unknown): Promise<string> {
  let outcome = "ignored";
  if (eventType === "checkout.session.completed" && isObject(data)) {
    const sessionId = "id" in data && typeof data.id === "string" ? data.id : null;
    const tier = paidCheckout(data) ? tierFromCheckoutSession(data) : null;
    const email = emailFromStripeObject(data);
    if (sessionId && /^cs_(?:test|live)_[A-Za-z0-9]+$/.test(sessionId) && tier && email) {
      const subscriptionId = "subscription" in data ? stripeReference(data.subscription) || undefined : undefined;
      const customerId = "customer" in data ? stripeReference(data.customer) || undefined : undefined;
      await createLicence(sessionId, email, tier, { subscriptionId, customerId });
      outcome = "issued";
    }
  } else if (eventType === "invoice.paid" && isObject(data) && "billing_reason" in data && data.billing_reason === "subscription_cycle") {
    const subscriptionId = invoiceSubscriptionId(data);
    const tier = tierFromInvoice(data);
    const customerId = "customer" in data ? stripeReference(data.customer) : null;
    const invoiceEmail = emailFromStripeObject(data);
    const current = subscriptionId ? [...issuedLicences.values()].find((licence) => licence.subscriptionId === subscriptionId) : undefined;
    if (current && tier === current.tier && (!invoiceEmail || invoiceEmail.toLowerCase() === current.email.toLowerCase()) && (!customerId || !current.customerId || customerId === current.customerId)) {
      await createLicence(current.sessionId, current.email, current.tier, { subscriptionId, customerId: customerId || undefined, renew: true });
      outcome = "renewed";
    }
  }
  processedStripeEvents.add(eventId);
  await persistLicences();
  return outcome;
}

async function stripeWebhook(request: Request): Promise<Response> {
  const contentLength = Number(request.headers.get("content-length") || 0);
  if (contentLength > MAX_WEBHOOK_BYTES) return json({ error: "Webhook body is too large." }, 400);
  const secret = Bun.env.STUBHEAD_STRIPE_WEBHOOK_SECRET;
  const rawBody = Buffer.from(await request.arrayBuffer());
  if (rawBody.length > MAX_WEBHOOK_BYTES || !secret || !verifyStripeSignature(rawBody, request.headers.get("stripe-signature"), secret)) {
    return json({ error: "Invalid Stripe signature." }, 400);
  }

  let event: unknown;
  try {
    event = JSON.parse(rawBody.toString("utf8"));
  } catch {
    return json({ error: "Signed webhook body is not valid JSON." }, 400);
  }
  if (!isObject(event) || !("id" in event) || typeof event.id !== "string" || !("type" in event) || typeof event.type !== "string" || !("data" in event) || !isObject(event.data) || !("object" in event.data)) {
    return json({ error: "Signed webhook event is incomplete." }, 400);
  }
  const eventId = event.id;
  if (processedStripeEvents.has(eventId)) return json({ received: true, duplicate: true });
  const pending = stripeEventTasks.get(eventId);
  if (pending) {
    try {
      await pending;
      return json({ received: true, duplicate: true });
    } catch {
      return json({ error: "Webhook processing failed; Stripe may retry." }, 500);
    }
  }
  const task = processStripeEvent(eventId, event.type, event.data.object);
  stripeEventTasks.set(eventId, task);
  try {
    return json({ received: true, outcome: await task });
  } catch {
    return json({ error: "Webhook processing failed; Stripe may retry." }, 500);
  } finally {
    stripeEventTasks.delete(eventId);
  }
}

function storedLicenceForSession(sessionId: string): StoredLicence | null {
  return [...issuedLicences.values()].find((licence) => licence.sessionId === sessionId) || null;
}
function htmlEscape(value: string): string {
  return value.replace(/[&<>"']/g, (character) => {
    if (character === "&") return "&amp;";
    if (character === "<") return "&lt;";
    if (character === ">") return "&gt;";
    if (character === '"') return "&quot;";
    return "&#39;";
  });
}

function licencePage(record: StoredLicence, request: Request, heading = "Payment verified") {
  const tier = plans[record.tier];
  const expiry = new Date(record.expiresAt * 1000).toISOString().slice(0, 10);
  const html = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="#f5f2e9"><title>${htmlEscape(heading)} — Stubhead</title><link rel="stylesheet" href="/styles.css"><script type="module" src="/thanks.ts"></script></head>
<body class="licence-page"><div class="page-shell"><header class="masthead thanks-masthead"><a class="brand" href="/" aria-label="Stubhead home"><span class="brand-stamp" aria-hidden="true">S<span>/</span></span><span class="brand-name">stubhead</span></a><p class="eyebrow">ORDER / VERIFIED</p></header><main class="licence-main"><p class="eyebrow"><span class="eyebrow-mark" aria-hidden="true"></span> ${htmlEscape(tier.name.toUpperCase())} · ${htmlEscape(tier.price.toUpperCase())}</p><h1>${htmlEscape(heading)}.<br><em>Your key is ready.</em></h1><p class="licence-intro">A signed ${htmlEscape(tier.name)} licence has been issued for <strong>${htmlEscape(record.email)}</strong>. Keep this key somewhere safe; it also unlocks syntax runs on uploaded files.</p><div class="licence-sheet"><div class="licence-meta"><span>LICENCE KEY / SBH1</span><span>EXPIRES ${htmlEscape(expiry)}</span></div><label class="visually-hidden" for="licence-key">Your Stubhead licence key</label><textarea id="licence-key" readonly spellcheck="false">${htmlEscape(record.key)}</textarea><div class="licence-actions"><button id="copy-licence" class="button button-primary" type="button">Copy key</button><button id="download-licence" class="button button-secondary" type="button">Download .licence</button><span id="licence-feedback" role="status" aria-live="polite"></span></div></div><p class="licence-note">The same key is available again at <a href="/resend?session_id=${encodeURIComponent(record.sessionId)}">your resend page</a>. Keep your original checkout email for support.</p><a class="back-link" href="/">← Return to the workbench</a></main></div></body></html>`;
  const forwardedProto = (request.headers.get("x-forwarded-proto") || "").split(",")[0].trim().toLowerCase();
  const secure = forwardedProto === "https" || new URL(request.url).protocol === "https:" ? "; Secure" : "";
  const maxAge = Math.max(0, record.expiresAt - Math.floor(Date.now() / 1000));
  return new Response(html, {
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
      "Set-Cookie": `sh_licence=${encodeURIComponent(record.key)}; Path=/; HttpOnly; SameSite=Lax; Max-Age=${maxAge}${secure}`,
    },
  });
}

function messagePage(status: number, title: string, message: string): Response {
  const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="#f5f2e9"><title>${htmlEscape(title)} — Stubhead</title><link rel="stylesheet" href="/styles.css"></head><body class="licence-page"><div class="page-shell"><header class="masthead thanks-masthead"><a class="brand" href="/" aria-label="Stubhead home"><span class="brand-stamp" aria-hidden="true">S<span>/</span></span><span class="brand-name">stubhead</span></a><p class="eyebrow">CHECKOUT / STATUS</p></header><main class="licence-main"><p class="eyebrow"><span class="eyebrow-mark" aria-hidden="true"></span> NO KEY ISSUED</p><h1>${htmlEscape(title)}.</h1><p class="licence-intro">${htmlEscape(message)}</p><a class="back-link" href="/#pricing">← Review plans</a></main></div></body></html>`;
  return new Response(html, { status, headers: { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer" } });
}

async function thanks(request: Request, ip: string): Promise<Response> {
  if (!rateAllowed(ip, "thanks", 10)) return messagePage(429, "Please wait a moment", "Too many verification requests came from this connection. Try again in a minute.");
  const sessionId = new URL(request.url).searchParams.get("session_id") || "";
  if (!/^cs_(?:test|live)_[A-Za-z0-9]+$/.test(sessionId)) return messagePage(400, "Checkout reference not recognised", "Use the checkout link from Stubhead and return with its session reference.");

  let record = storedLicenceForSession(sessionId);
  for (let attempt = 0; !record && attempt < 40; attempt += 1) {
    await pause(250);
    record = storedLicenceForSession(sessionId);
  }
  if (record) return licencePage(record, request);

  if (Bun.env.STUBHEAD_STRIPE_CLI_FALLBACK === "1") {
    try {
      const purchase = await verifiedPurchase(sessionId);
      if (!purchase) return messagePage(402, "Payment not verified", "No completed purchase for a supported Stubhead plan was found. Finish checkout, then return to this page.");
      record = await createLicence(sessionId, purchase.email, purchase.tier);
      return licencePage(record, request);
    } catch {
      return messagePage(503, "We could not verify this checkout", "The payment verification service is unavailable right now. Try this page again in a moment; no key has been issued yet.");
    }
  }
  return messagePage(202, "Your licence is being prepared", "Stripe has returned your checkout. The signed key will appear here as soon as the payment webhook is verified; reload this page in a moment.");
}

function resend(request: Request, ip: string): Response {
  if (!rateAllowed(ip, "resend", 10)) return messagePage(429, "Please wait a moment", "Too many resend requests came from this connection. Try again in a minute.");
  const sessionId = new URL(request.url).searchParams.get("session_id") || "";
  if (!/^cs_(?:test|live)_[A-Za-z0-9]+$/.test(sessionId)) return messagePage(400, "Checkout reference not recognised", "Open the resend link from your original Stubhead checkout.");
  const record = storedLicenceForSession(sessionId);
  if (!record) return messagePage(404, "No licence found for this checkout", "Complete the payment verification first. If you have paid, return to the original thanks link.");
  return licencePage(record, request, "Your licence is here again");
}

const mimeTypes: Record<string, string> = {
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".ts": "text/javascript; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
};

async function serveStatic(request: Request): Promise<Response> {
  let pathname: string;
  try {
    pathname = decodeURIComponent(new URL(request.url).pathname);
  } catch {
    return new Response("Bad path", { status: 400 });
  }
  const relative = pathname === "/" ? "/index.html" : pathname;
  if (relative.includes("\\") || relative.includes("\0")) return new Response("Not found", { status: 404 });
  const filePath = resolve(PUBLIC_DIR, `.${relative}`);
  if (!filePath.startsWith(`${PUBLIC_DIR}${sep}`)) return new Response("Not found", { status: 404 });
  const file = Bun.file(filePath);
  if (!(await file.exists())) return new Response("Not found", { status: 404 });
  return new Response(file, {
    headers: {
      "Content-Type": mimeTypes[extname(filePath).toLowerCase()] || "application/octet-stream",
      "X-Content-Type-Options": "nosniff",
      "Cache-Control": "no-cache",
    },
  });
}

async function handle(request: Request, ip: string): Promise<Response> {
  const url = new URL(request.url);
  if (url.pathname === "/checkout" && request.method === "GET") return checkoutRedirect(request, ip);
  if (url.pathname === "/thanks" && request.method === "GET") return thanks(request, ip);
  if (url.pathname === "/resend" && request.method === "GET") return resend(request, ip);
  if (url.pathname === "/api/inspect" && request.method === "POST") {
    if (!rateAllowed(ip, "inspect", 12)) return json({ error: "Too many file inspections. Try again in a minute." }, 429);
    return inspectUpload(request);
  }
  if (url.pathname === "/api/run" && request.method === "POST") {
    if (!rateAllowed(ip, "run", 30)) return json({ error: "Too many runs. Try again in a minute." }, 429);
    return runSyntax(request);
  }
  if (url.pathname === "/api/demo" && request.method === "GET") {
    if (!rateAllowed(ip, "demo", 20)) return json({ error: "Too many demo loads. Try again in a minute." }, 429);
    return loadDemo();
  }
  if (url.pathname === "/api/stripe-webhook" && request.method === "POST") return stripeWebhook(request);
  if (url.pathname.startsWith("/api/")) return json({ error: "API route not found." }, 404);
  if (request.method !== "GET" && request.method !== "HEAD") return new Response("Method not allowed", { status: 405 });
  return serveStatic(request);
}

validatePlanConfiguration();
await loadLicences();
setInterval(() => {
  const now = Date.now();
  for (const [id, record] of datasets) {
    if (record.expiresAt <= now) void removeDataset(id);
  }
  for (const [key, bucket] of rateBuckets) {
    if (now - bucket.startedAt >= RATE_WINDOW_MS) rateBuckets.delete(key);
  }
}, 60_000).unref();

const port = Number.parseInt(Bun.env.PORT || "3000", 10);
if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error("PORT must be between 1 and 65535.");
const server = Bun.serve({
  hostname: "0.0.0.0",
  port,
  fetch(request, instance) {
    const flyClientIp = request.headers.get("fly-client-ip")?.trim();
    const forwardedIp = request.headers.get("x-forwarded-for")?.split(",")[0]?.trim();
    const ip = flyClientIp || forwardedIp || instance.requestIP(request)?.address || "unknown";
    return handle(request, ip);
  },
});
console.log(`Stubhead workbench listening on http://0.0.0.0:${server.port}`);
