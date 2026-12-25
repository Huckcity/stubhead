import { Database } from "bun:sqlite";
import { chmod, copyFile, mkdir, mkdtemp, rm } from "node:fs/promises";
import { createHmac, createPrivateKey, randomBytes, randomUUID, sign as signBytes, timingSafeEqual } from "node:crypto";
import { dirname, extname, join, resolve, sep } from "node:path";
import { homedir, tmpdir } from "node:os";
import {
  dbConsumeSsoState,
  dbFindActiveSeatByEmail,
  dbGetSsoConfigByOrg,
  dbGetSsoConfigByParent,
  dbGetSsoConfigBySlug,
  dbInsertSsoState,
  dbPruneExpiredSsoStates,
  dbUpsertSsoConfig,
  initSsoTables,
  type SsoConfigRecord,
} from "./db";
import { isEmailConfigured, sendLicenceEmail } from "./email";

const SITE_DIR = import.meta.dir;
const PUBLIC_DIR = resolve(SITE_DIR, "public");
const DEMO_PATH = resolve(SITE_DIR, "demo", "demo.sav");
const STUBHEAD = Bun.env.STUBHEAD_BIN || resolve(SITE_DIR, "..", "target", "release", "stubhead");
const STRIPE_CLI = Bun.env.STRIPE_CLI_PATH || join(homedir(), ".local", "bin", "stripe");
const DATA_DIR = Bun.env.STUBHEAD_DATA_DIR || join(homedir(), ".local", "share", "stubhead");
const DB_PATH = Bun.env.STUBHEAD_DB_PATH || join(DATA_DIR, "stubhead.db");
const LEGACY_LICENCE_STORE_PATH = join(DATA_DIR, "issued-licences.json");
const DATASETS_ROOT = Bun.env.STUBHEAD_DATA_DIR ? join(DATA_DIR, "datasets") : tmpdir();

const DATASET_TTL_MS = 60 * 60 * 1000;
const MAX_UPLOAD_BYTES = 100 * 1024 * 1024;
const MAX_MULTIPART_OVERHEAD_BYTES = 1024 * 1024;
const MAX_SYNTAX_BYTES = 512 * 1024;
const MAX_JSON_BODY_BYTES = MAX_SYNTAX_BYTES + 64 * 1024;
const MAX_CHILD_STDOUT_BYTES = 20 * 1024 * 1024;
const MAX_CHILD_STDERR_BYTES = 1024 * 1024;
const MAX_CONCURRENT_CHILDREN = 4;
const MAX_PROJECTS_PER_OWNER = 100;
const RATE_WINDOW_MS = 60_000;
const MAX_WEBHOOK_BYTES = 5 * 1024 * 1024;

const datasets = new Map<string, DatasetRecord>();
const rateBuckets = new Map<string, { startedAt: number; count: number }>();
const licenceIssuance = new Map<string, Promise<StoredLicence>>();
const stripeEventTasks = new Map<string, Promise<string>>();
let activeCliProcesses = 0;

type Tier = "pro" | "team" | "site";
type LicenceStatus = "active" | "revoked";
type OutputFormat = "csv" | "html" | "both";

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
  seatsLimit: number;
  status: LicenceStatus;
  revokedAt?: number;
  revokeReason?: string;
  createdAt: number;
  updatedAt: number;
};

type TeamSeatRecord = {
  id: string;
  parentSessionId: string;
  seatEmail: string;
  key: string;
  expiresAt: number;
  status: LicenceStatus;
  createdAt: number;
  revokedAt: number | null;
};

type ProjectRecord = {
  id: string;
  ownerEmail: string;
  name: string;
  syntax: string;
  datasetFilename: string | null;
  createdAt: number;
  updatedAt: number;
};

type BatchJobRecord = {
  id: string;
  ownerEmail: string;
  status: string;
  datasetFilename: string;
  syntax: string;
  format: string;
  outputCsv: string | null;
  outputHtml: string | null;
  exitCode: number | null;
  stderr: string | null;
  createdAt: number;
  completedAt: number | null;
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

type VerifiedLicenceClaims = {
  key: string;
  email: string;
  tier: Tier;
  seats: number;
  expiresAt: number;
  order: string;
  isSeat: boolean;
  parentSessionId?: string;
  seatId?: string;
};

type AuthResult =
  | { ok: true; claims: VerifiedLicenceClaims }
  | { ok: false; status: number; code: string; error: string; revoked?: boolean };

const plans: Record<
  Tier,
  { priceId: string; paymentLinkId: string; paymentLink: string; name: string; price: string; seats: number; seatLabel: string }
> = {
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

function isObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function isTier(value: unknown): value is Tier {
  return value === "pro" || value === "team" || value === "site";
}

function isValidEmail(value: unknown): value is string {
  return typeof value === "string" && value.length <= 320 && /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(value.trim());
}

function json(data: unknown, status = 200, extraHeaders: Record<string, string> = {}): Response {
  return Response.json(data, {
    status,
    headers: {
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      ...extraHeaders,
    },
  });
}

function cookieSecurityAttr(request: Request): string {
  const forwardedProto = (request.headers.get("x-forwarded-proto") || "").split(",")[0].trim().toLowerCase();
  return forwardedProto === "https" || new URL(request.url).protocol === "https:" ? "; Secure" : "";
}

function buildLicenceCookie(key: string, expiresAt: number, request: Request): string {
  const nowSec = Math.floor(Date.now() / 1000);
  const maxAge = expiresAt === 0 ? 366 * 24 * 60 * 60 : Math.max(0, expiresAt - nowSec);
  return `sh_licence=${encodeURIComponent(key)}; Path=/; HttpOnly; SameSite=Lax; Max-Age=${maxAge}${cookieSecurityAttr(request)}`;
}

function clearLicenceCookie(request: Request): string {
  return `sh_licence=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0${cookieSecurityAttr(request)}`;
}

// ── SQLite Durable Store ─────────────────────────────────────────────────────

type LicenceRow = {
  session_id: string;
  email: string;
  tier: string;
  key: string;
  expires_at: number;
  subscription_id: string | null;
  customer_id: string | null;
  seats_limit: number;
  status: string;
  revoked_at: number | null;
  revoke_reason: string | null;
  created_at: number;
  updated_at: number;
};

type TeamSeatRow = {
  id: string;
  parent_session_id: string;
  seat_email: string;
  key: string;
  expires_at: number;
  status: string;
  created_at: number;
  revoked_at: number | null;
};

type DatasetRow = {
  id: string;
  directory: string;
  filename: string;
  expires_at: number;
  is_demo: number;
  summary_json: string;
};

type ProjectRow = {
  id: string;
  owner_email: string;
  name: string;
  syntax: string;
  dataset_filename: string | null;
  created_at: number;
  updated_at: number;
};

type BatchJobRow = {
  id: string;
  owner_email: string;
  status: string;
  dataset_filename: string;
  syntax: string;
  format: string;
  output_csv: string | null;
  output_html: string | null;
  exit_code: number | null;
  stderr: string | null;
  created_at: number;
  completed_at: number | null;
};

function mapLicenceRow(row: LicenceRow): StoredLicence {
  return {
    sessionId: row.session_id,
    email: row.email,
    tier: isTier(row.tier) ? row.tier : "pro",
    key: row.key,
    expiresAt: row.expires_at,
    ...(row.subscription_id ? { subscriptionId: row.subscription_id } : {}),
    ...(row.customer_id ? { customerId: row.customer_id } : {}),
    seatsLimit: row.seats_limit,
    status: row.status === "revoked" ? "revoked" : "active",
    ...(row.revoked_at !== null ? { revokedAt: row.revoked_at } : {}),
    ...(row.revoke_reason ? { revokeReason: row.revoke_reason } : {}),
    createdAt: row.created_at,
    updatedAt: row.updated_at,
  };
}

function mapSeatRow(row: TeamSeatRow): TeamSeatRecord {
  return {
    id: row.id,
    parentSessionId: row.parent_session_id,
    seatEmail: row.seat_email,
    key: row.key,
    expiresAt: row.expires_at,
    status: row.status === "revoked" ? "revoked" : "active",
    createdAt: row.created_at,
    revokedAt: row.revoked_at,
  };
}

function mapProjectRow(row: ProjectRow): ProjectRecord {
  return {
    id: row.id,
    ownerEmail: row.owner_email,
    name: row.name,
    syntax: row.syntax,
    datasetFilename: row.dataset_filename,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
  };
}

function mapBatchJobRow(row: BatchJobRow): BatchJobRecord {
  return {
    id: row.id,
    ownerEmail: row.owner_email,
    status: row.status,
    datasetFilename: row.dataset_filename,
    syntax: row.syntax,
    format: row.format,
    outputCsv: row.output_csv,
    outputHtml: row.output_html,
    exitCode: row.exit_code,
    stderr: row.stderr,
    createdAt: row.created_at,
    completedAt: row.completed_at,
  };
}

let db!: Database;

async function initDatabase(): Promise<void> {
  const dbDir = dirname(DB_PATH);
  await mkdir(dbDir, { recursive: true, mode: 0o700 });
  await chmod(dbDir, 0o700);
  if (Bun.env.STUBHEAD_DATA_DIR) {
    await mkdir(DATASETS_ROOT, { recursive: true, mode: 0o700 });
    await chmod(DATASETS_ROOT, 0o700);
  }

  db = new Database(DB_PATH, { create: true });
  await chmod(DB_PATH, 0o600).catch(() => {});

  db.exec(`
    PRAGMA journal_mode = WAL;
    PRAGMA synchronous = NORMAL;
    PRAGMA busy_timeout = 5000;
    PRAGMA foreign_keys = ON;

    CREATE TABLE IF NOT EXISTS licences (
      session_id TEXT PRIMARY KEY,
      email TEXT NOT NULL,
      tier TEXT NOT NULL,
      key TEXT NOT NULL UNIQUE,
      expires_at INTEGER NOT NULL,
      subscription_id TEXT,
      customer_id TEXT,
      seats_limit INTEGER NOT NULL,
      status TEXT NOT NULL DEFAULT 'active',
      revoked_at INTEGER,
      revoke_reason TEXT,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_licences_key ON licences(key);
    CREATE INDEX IF NOT EXISTS idx_licences_sub ON licences(subscription_id);
    CREATE INDEX IF NOT EXISTS idx_licences_cust ON licences(customer_id);
    CREATE INDEX IF NOT EXISTS idx_licences_email ON licences(email);

    CREATE TABLE IF NOT EXISTS team_seats (
      id TEXT PRIMARY KEY,
      parent_session_id TEXT NOT NULL,
      seat_email TEXT NOT NULL,
      key TEXT NOT NULL UNIQUE,
      expires_at INTEGER NOT NULL,
      status TEXT NOT NULL DEFAULT 'active',
      created_at INTEGER NOT NULL,
      revoked_at INTEGER
    );
    CREATE INDEX IF NOT EXISTS idx_team_seats_parent ON team_seats(parent_session_id);
    CREATE INDEX IF NOT EXISTS idx_team_seats_key ON team_seats(key);

    CREATE TABLE IF NOT EXISTS processed_stripe_events (
      event_id TEXT PRIMARY KEY,
      event_type TEXT NOT NULL,
      outcome TEXT NOT NULL,
      processed_at INTEGER NOT NULL
    );

    CREATE TABLE IF NOT EXISTS datasets (
      id TEXT PRIMARY KEY,
      directory TEXT NOT NULL,
      filename TEXT NOT NULL,
      expires_at INTEGER NOT NULL,
      is_demo INTEGER NOT NULL,
      summary_json TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS projects (
      id TEXT PRIMARY KEY,
      owner_email TEXT NOT NULL,
      name TEXT NOT NULL,
      syntax TEXT NOT NULL,
      dataset_filename TEXT,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_projects_owner ON projects(owner_email);

    CREATE TABLE IF NOT EXISTS batch_jobs (
      id TEXT PRIMARY KEY,
      owner_email TEXT NOT NULL,
      status TEXT NOT NULL,
      dataset_filename TEXT NOT NULL,
      syntax TEXT NOT NULL,
      format TEXT NOT NULL,
      output_csv TEXT,
      output_html TEXT,
      exit_code INTEGER,
      stderr TEXT,
      created_at INTEGER NOT NULL,
      completed_at INTEGER
    );
    CREATE INDEX IF NOT EXISTS idx_batch_jobs_owner ON batch_jobs(owner_email);
  `);

  initSsoTables(db);
  await migrateLegacyLicences();
  await restorePersistedDatasets();
}

async function migrateLegacyLicences(): Promise<void> {
  const countRow = db.query<{ count: number }, []>("SELECT COUNT(*) AS count FROM licences").get();
  if ((countRow?.count ?? 0) > 0) return;

  const file = Bun.file(LEGACY_LICENCE_STORE_PATH);
  if (!(await file.exists())) return;

  let parsed: unknown;
  try {
    parsed = await file.json();
  } catch {
    throw new Error("Legacy issued-licences.json could not be parsed.");
  }

  let records: unknown[] = [];
  let eventIds: unknown[] = [];
  if (Array.isArray(parsed)) {
    records = parsed;
  } else if (isObject(parsed) && Array.isArray(parsed.licences)) {
    records = parsed.licences;
    if (Array.isArray(parsed.processedEventIds)) eventIds = parsed.processedEventIds;
  } else {
    throw new Error("Legacy issued licence store has an invalid shape.");
  }

  const nowSec = Math.floor(Date.now() / 1000);
  const insertLicence = db.prepare(`
    INSERT OR IGNORE INTO licences (
      session_id, email, tier, key, expires_at, subscription_id, customer_id,
      seats_limit, status, revoked_at, revoke_reason, created_at, updated_at
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'active', NULL, NULL, ?, ?)
  `);
  const insertEvent = db.prepare(`
    INSERT OR IGNORE INTO processed_stripe_events (event_id, event_type, outcome, processed_at)
    VALUES (?, 'legacy.import', 'imported', ?)
  `);

  const migrateTx = db.transaction(() => {
    for (const value of records) {
      if (
        !isObject(value) ||
        typeof value.sessionId !== "string" ||
        typeof value.email !== "string" ||
        !isTier(value.tier) ||
        typeof value.key !== "string" ||
        typeof value.expiresAt !== "number"
      ) {
        continue;
      }
      const subscriptionId = typeof value.subscriptionId === "string" ? value.subscriptionId : null;
      const customerId = typeof value.customerId === "string" ? value.customerId : null;
      insertLicence.run(
        value.sessionId,
        value.email,
        value.tier,
        value.key,
        value.expiresAt,
        subscriptionId,
        customerId,
        plans[value.tier].seats,
        nowSec,
        nowSec,
      );
    }
    for (const eventId of eventIds) {
      if (typeof eventId === "string") insertEvent.run(eventId, nowSec);
    }
  });
  migrateTx();
}

async function restorePersistedDatasets(): Promise<void> {
  const rows = db
    .query<DatasetRow, []>("SELECT id, directory, filename, expires_at, is_demo, summary_json FROM datasets")
    .all();
  const now = Date.now();
  const deleteStmt = db.prepare("DELETE FROM datasets WHERE id = ?");
  for (const row of rows) {
    const savFile = Bun.file(join(row.directory, "dataset.sav"));
    if (row.expires_at <= now || !(await savFile.exists())) {
      deleteStmt.run(row.id);
      await rm(row.directory, { recursive: true, force: true }).catch(() => {});
      continue;
    }
    try {
      const summary = JSON.parse(row.summary_json) as DatasetSummary;
      datasets.set(row.id, {
        id: row.id,
        directory: row.directory,
        filename: row.filename,
        expiresAt: row.expires_at,
        isDemo: row.is_demo === 1,
        summary,
      });
    } catch {
      deleteStmt.run(row.id);
    }
  }
}

function saveDatasetRecord(record: DatasetRecord): void {
  datasets.set(record.id, record);
  db.prepare(
    `INSERT OR REPLACE INTO datasets (id, directory, filename, expires_at, is_demo, summary_json)
     VALUES (?, ?, ?, ?, ?, ?)`,
  ).run(record.id, record.directory, record.filename, record.expiresAt, record.isDemo ? 1 : 0, JSON.stringify(record.summary));
}

async function removeDataset(id: string): Promise<void> {
  const entry = datasets.get(id);
  datasets.delete(id);
  db.prepare("DELETE FROM datasets WHERE id = ?").run(id);
  if (entry) {
    await rm(entry.directory, { recursive: true, force: true }).catch(() => {});
  }
}

function dbGetLicenceBySession(sessionId: string): StoredLicence | null {
  const row = db.query<LicenceRow, [string]>("SELECT * FROM licences WHERE session_id = ?").get(sessionId);
  return row ? mapLicenceRow(row) : null;
}

function dbGetLicenceByKey(key: string): StoredLicence | null {
  const row = db.query<LicenceRow, [string]>("SELECT * FROM licences WHERE key = ?").get(key);
  return row ? mapLicenceRow(row) : null;
}

function dbGetLicencesBySubscription(subscriptionId: string): StoredLicence[] {
  return db
    .query<LicenceRow, [string]>("SELECT * FROM licences WHERE subscription_id = ?")
    .all(subscriptionId)
    .map(mapLicenceRow);
}

function dbGetLicencesByCustomer(customerId: string): StoredLicence[] {
  return db
    .query<LicenceRow, [string]>("SELECT * FROM licences WHERE customer_id = ?")
    .all(customerId)
    .map(mapLicenceRow);
}

function dbGetLicencesByEmail(email: string): StoredLicence[] {
  return db
    .query<LicenceRow, [string]>("SELECT * FROM licences WHERE lower(email) = lower(?)")
    .all(email)
    .map(mapLicenceRow);
}

function dbUpsertLicence(record: StoredLicence): void {
  db.prepare(`
    INSERT INTO licences (
      session_id, email, tier, key, expires_at, subscription_id, customer_id,
      seats_limit, status, revoked_at, revoke_reason, created_at, updated_at
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(session_id) DO UPDATE SET
      email = excluded.email,
      tier = excluded.tier,
      key = excluded.key,
      expires_at = excluded.expires_at,
      subscription_id = COALESCE(excluded.subscription_id, licences.subscription_id),
      customer_id = COALESCE(excluded.customer_id, licences.customer_id),
      seats_limit = excluded.seats_limit,
      status = excluded.status,
      revoked_at = excluded.revoked_at,
      revoke_reason = excluded.revoke_reason,
      updated_at = excluded.updated_at
  `).run(
    record.sessionId,
    record.email,
    record.tier,
    record.key,
    record.expiresAt,
    record.subscriptionId ?? null,
    record.customerId ?? null,
    record.seatsLimit,
    record.status,
    record.revokedAt ?? null,
    record.revokeReason ?? null,
    record.createdAt,
    record.updatedAt,
  );
}

function dbRevokeLicencesAndSeats(sessionIds: string[], reason: string): number {
  if (!sessionIds.length) return 0;
  const nowSec = Math.floor(Date.now() / 1000);
  const revokeLicence = db.prepare(`
    UPDATE licences
    SET status = 'revoked', revoked_at = COALESCE(revoked_at, ?), revoke_reason = ?, updated_at = ?
    WHERE session_id = ?
  `);
  const revokeSeats = db.prepare(`
    UPDATE team_seats
    SET status = 'revoked', revoked_at = COALESCE(revoked_at, ?)
    WHERE parent_session_id = ? AND status = 'active'
  `);
  let revokedCount = 0;
  const tx = db.transaction(() => {
    for (const sid of sessionIds) {
      const res = revokeLicence.run(nowSec, reason, nowSec, sid);
      if (res.changes > 0) revokedCount += 1;
      revokeSeats.run(nowSec, sid);
    }
  });
  tx();
  return revokedCount;
}

function dbHasProcessedStripeEvent(eventId: string): boolean {
  const row = db
    .query<{ event_id: string }, [string]>("SELECT event_id FROM processed_stripe_events WHERE event_id = ?")
    .get(eventId);
  return row !== null;
}

function dbRecordProcessedStripeEvent(eventId: string, eventType: string, outcome: string): void {
  const nowSec = Math.floor(Date.now() / 1000);
  db.prepare(
    `INSERT OR IGNORE INTO processed_stripe_events (event_id, event_type, outcome, processed_at)
     VALUES (?, ?, ?, ?)`,
  ).run(eventId, eventType, outcome, nowSec);
}

function dbGetSeatByKey(key: string): TeamSeatRecord | null {
  const row = db.query<TeamSeatRow, [string]>("SELECT * FROM team_seats WHERE key = ?").get(key);
  return row ? mapSeatRow(row) : null;
}

function dbGetSeatById(id: string): TeamSeatRecord | null {
  const row = db.query<TeamSeatRow, [string]>("SELECT * FROM team_seats WHERE id = ?").get(id);
  return row ? mapSeatRow(row) : null;
}

function dbListSeatsForParent(parentSessionId: string): TeamSeatRecord[] {
  return db
    .query<TeamSeatRow, [string]>("SELECT * FROM team_seats WHERE parent_session_id = ? ORDER BY created_at DESC")
    .all(parentSessionId)
    .map(mapSeatRow);
}

function dbCountActiveSeats(parentSessionId: string): number {
  const row = db
    .query<{ count: number }, [string]>(
      "SELECT COUNT(*) AS count FROM team_seats WHERE parent_session_id = ? AND status = 'active'",
    )
    .get(parentSessionId);
  return row?.count ?? 0;
}

function dbInsertTeamSeat(seat: TeamSeatRecord): void {
  db.prepare(`
    INSERT INTO team_seats (id, parent_session_id, seat_email, key, expires_at, status, created_at, revoked_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
  `).run(
    seat.id,
    seat.parentSessionId,
    seat.seatEmail,
    seat.key,
    seat.expiresAt,
    seat.status,
    seat.createdAt,
    seat.revokedAt,
  );
}

function dbRevokeTeamSeat(id: string, parentSessionId: string): number | null {
  const nowSec = Math.floor(Date.now() / 1000);
  const res = db
    .prepare(
      `UPDATE team_seats SET status = 'revoked', revoked_at = COALESCE(revoked_at, ?)
       WHERE id = ? AND parent_session_id = ?`,
    )
    .run(nowSec, id, parentSessionId);
  return res.changes > 0 ? nowSec : null;
}

// ── Plan Validation & Rate Limiting ──────────────────────────────────────────

function checkoutTierForPrice(priceId: string): Tier | null {
  for (const tier of ["pro", "team", "site"] as const) {
    if (plans[tier].priceId === priceId) return tier;
  }
  return null;
}

function tierForPaymentLink(paymentLinkId: string): Tier | null {
  for (const tier of ["pro", "team", "site"] as const) {
    if (plans[tier].paymentLinkId === paymentLinkId) return tier;
  }
  return null;
}

const BILLING_PORTAL_URL = "https://billing.stripe.com/p/login/3cI3cwcS0c3Lbc5ceh9fW00";
const SUPPORT_EMAIL = "support@stubhead.com";
let stripeLiveMode = false;

function validatePlanConfiguration(): void {
  const deployed = Boolean(Bun.env.FLY_APP_NAME) || Bun.env.NODE_ENV === "production";
  const priceIds = new Set<string>();
  const paymentLinkIds = new Set<string>();
  const linkModes = new Set<boolean>();
  for (const tier of ["pro", "team", "site"] as const) {
    const suffix = tier.toUpperCase();
    const envValues = [
      Bun.env[`STUBHEAD_PRICE_${suffix}`],
      Bun.env[`STUBHEAD_PAYMENT_LINK_ID_${suffix}`],
      Bun.env[`STUBHEAD_PAYMENT_LINK_${suffix}`],
    ];
    if ((deployed || envValues.some(Boolean)) && envValues.some((value) => !value)) {
      throw new Error(`Stripe ${tier} plan needs matching price, payment-link id, and payment-link URL environment values.`);
    }
    const plan = plans[tier];
    if (!/^price_[A-Za-z0-9]+$/.test(plan.priceId) || !/^plink_[A-Za-z0-9]+$/.test(plan.paymentLinkId)) {
      throw new Error(`Stripe ${tier} plan has an invalid price or payment-link id.`);
    }
    const link = new URL(plan.paymentLink);
    if (link.protocol !== "https:" || link.hostname !== "buy.stripe.com") {
      throw new Error(`Stripe ${tier} plan must use a fixed buy.stripe.com link.`);
    }
    linkModes.add(!link.pathname.startsWith("/test_"));
    if (priceIds.has(plan.priceId) || paymentLinkIds.has(plan.paymentLinkId)) {
      throw new Error("Stripe plan ids must map to exactly one tier.");
    }
    priceIds.add(plan.priceId);
    paymentLinkIds.add(plan.paymentLinkId);
    if (checkoutTierForPrice(plan.priceId) !== tier || tierForPaymentLink(plan.paymentLinkId) !== tier) {
      throw new Error(`Stripe ${tier} plan has no unique price-to-link mapping.`);
    }
  }
  if (linkModes.size !== 1) {
    throw new Error("Stripe payment links cannot mix test and live modes.");
  }
  stripeLiveMode = linkModes.has(true);
  if (stripeLiveMode && Bun.env.ALLOW_LIVE !== "1") {
    throw new Error("Live Stripe payment links configured but ALLOW_LIVE is not 1 — refusing to start.");
  }
  if (
    deployed &&
    (!Bun.env.STUBHEAD_STRIPE_WEBHOOK_SECRET || (!Bun.env.STUBHEAD_SIGNING_KEY_PEM && !Bun.env.STUBHEAD_SIGNING_KEY_PATH))
  ) {
    throw new Error("Fly requires the Stripe webhook secret and a licence signing key.");
  }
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

// ── Stream & Process Helpers ─────────────────────────────────────────────────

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

async function readJsonCapped(
  request: Request,
  maxBytes = MAX_JSON_BODY_BYTES,
): Promise<{ ok: true; data: unknown } | { ok: false; response: Response }> {
  const contentLength = Number(request.headers.get("content-length") || 0);
  if (contentLength > maxBytes) return { ok: false, response: json({ error: "Request body is too large." }, 413) };
  const rawBody = await readBodyCapped(request.body, maxBytes);
  if (!rawBody) return { ok: false, response: json({ error: "Request body is too large." }, 413) };
  try {
    return { ok: true, data: JSON.parse(new TextDecoder().decode(rawBody)) };
  } catch {
    return { ok: false, response: json({ error: "Request body must be valid JSON." }, 400) };
  }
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

// A script can grow its data without opening a file (`ADD FILES /FILE=* /FILE=*` doubles
// it each time), so each engine process gets an address-space limit below the machine's
// 1 GB: a runaway script fails by itself, and the server keeps its memory.
const CHILD_MEMORY_KB = 768 * 1024;

async function runStubhead(args: string[], cwd: string, timeoutMs = 30_000) {
  if (activeCliProcesses >= MAX_CONCURRENT_CHILDREN) throw new Error("CLI_CONCURRENCY_LIMIT");
  activeCliProcesses += 1;
  try {
    const limited = `ulimit -v ${CHILD_MEMORY_KB} 2>/dev/null; exec "$0" "$@"`;
    const child = Bun.spawn(["/bin/sh", "-c", limited, STUBHEAD, ...args], {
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

// Every hosted run goes through `stubhead run --data`. The CLI refuses file and shell
// commands by name (it reads the script with the engine's own tokenizer, so `SPLIT FILE`
// or a label that says "file" are not mistaken for them), and the engine denies syntax
// every file except the supplied dataset (crates/syntax/src/fsio.rs). The server keeps
// no word list of its own: a second copy matched words anywhere in the script.

// The CLI words its refusals for its own command line ("when a dataset is supplied
// with --data"); in the browser the dataset is attached for the user.
function hostedMessage(stderr: string): string {
  if (/^memory allocation of \d+ bytes failed/m.test(stderr)) {
    return "This script needs more memory than the hosted workbench allows. The desktop app and the CLI have no such limit.";
  }
  return stderr.replaceAll("when a dataset is supplied with --data", "in the hosted workbench");
}

// ── Dataset Inspection ───────────────────────────────────────────────────────

function readVariable(value: unknown, fallbackIndex: number): Variable | null {
  if (!isObject(value) || typeof value.name !== "string") return null;
  let valueLabels: Variable["value_labels"] = null;
  if (Array.isArray(value.value_labels)) {
    const entries: unknown[] = value.value_labels;
    valueLabels = entries.flatMap((entry) => {
      if (!isObject(entry) || !("value" in entry) || !("label" in entry)) return [];
      if ((typeof entry.value !== "number" && typeof entry.value !== "string") || typeof entry.label !== "string") return [];
      return [{ value: entry.value, label: entry.label }];
    });
  }
  return {
    index: typeof value.index === "number" ? value.index : fallbackIndex,
    name: value.name,
    type: typeof value.type === "string" ? value.type : "unknown",
    ...(typeof value.width === "number" ? { width: value.width } : {}),
    label: typeof value.label === "string" ? value.label : "",
    format: typeof value.format === "string" ? value.format : "",
    measure: typeof value.measure === "string" ? value.measure : "unknown",
    value_labels: valueLabels,
  };
}

function readSavDump(value: unknown): { nCases: number; variables: Variable[]; data: object; fileLabel: string } {
  if (!isObject(value) || typeof value.n_cases !== "number" || !Number.isSafeInteger(value.n_cases) || value.n_cases < 0) {
    throw new Error("Stubhead returned an unreadable dataset description.");
  }
  if (!Array.isArray(value.variables) || !isObject(value.data)) {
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
    fileLabel: typeof value.file_label === "string" ? value.file_label : "",
  };
}

async function createDatasetTempDir(): Promise<string> {
  await mkdir(DATASETS_ROOT, { recursive: true, mode: 0o700 });
  const directory = await mkdtemp(join(DATASETS_ROOT, "stubhead-"));
  await chmod(directory, 0o700);
  return directory;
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

function validateUploadedFile(upload: unknown): { ok: true; file: File } | { ok: false; response: Response } {
  if (!(upload instanceof File)) {
    return { ok: false, response: json({ error: "Choose a .sav or .zsav file to inspect." }, 400) };
  }
  if (!upload.name || upload.name.includes("/") || upload.name.includes("\\") || upload.name === "." || upload.name === "..") {
    return { ok: false, response: json({ error: "File paths are not accepted. Choose a file from your device." }, 400) };
  }
  const extension = extname(upload.name).toLowerCase();
  if (extension !== ".sav" && extension !== ".zsav") {
    return { ok: false, response: json({ error: "Only .sav and .zsav files are supported." }, 415) };
  }
  if (upload.size < 1) return { ok: false, response: json({ error: "This file is empty." }, 400) };
  if (upload.size > MAX_UPLOAD_BYTES) return { ok: false, response: json({ error: "Upload exceeds the 100 MB limit." }, 413) };
  return { ok: true, file: upload };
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
  const checked = validateUploadedFile(form.get("file"));
  if (!checked.ok) return checked.response;
  const upload = checked.file;

  const directory = await createDatasetTempDir();
  const datasetPath = join(directory, "dataset.sav");
  try {
    await Bun.write(datasetPath, upload);
    const record = await inspectPath(directory, datasetPath, upload.name, false);
    saveDatasetRecord(record);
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
  const directory = await createDatasetTempDir();
  const datasetPath = join(directory, "dataset.sav");
  try {
    await copyFile(DEMO_PATH, datasetPath);
    const record = await inspectPath(directory, datasetPath, "stubhead-survey-demo.sav", true);
    saveDatasetRecord(record);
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

// ── Licence Signing, Verification & Auth ─────────────────────────────────────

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

function extractLicenceKey(request: Request): string | null {
  const auth = request.headers.get("authorization");
  if (auth && /^bearer\s+/i.test(auth)) {
    const token = auth.replace(/^bearer\s+/i, "").trim();
    if (token) return token;
  }
  return readCookie(request, "sh_licence");
}

function parseVerifiedLicencePayload(key: string): LicencePayload | null {
  const parts = key.trim().split(".");
  if (parts.length !== 3 || parts[0] !== "SBH1") return null;
  try {
    const raw = Buffer.from(parts[1], "base64url").toString("utf8");
    const parsed: unknown = JSON.parse(raw);
    if (!isObject(parsed)) return null;
    if (
      parsed.v !== 1 ||
      parsed.product !== "stubhead" ||
      !isTier(parsed.tier) ||
      typeof parsed.email !== "string" ||
      typeof parsed.seats !== "number" ||
      typeof parsed.iat !== "number" ||
      typeof parsed.exp !== "number"
    ) {
      return null;
    }
    const order = typeof parsed.order === "string" ? parsed.order : "";
    return {
      v: 1,
      product: "stubhead",
      tier: parsed.tier,
      email: parsed.email,
      seats: parsed.seats,
      iat: parsed.iat,
      exp: parsed.exp,
      order,
    };
  } catch {
    return null;
  }
}

function parseSeatOrder(order: string): { parentSessionId: string; seatId: string } | null {
  if (!order.startsWith("seat:")) return null;
  const rest = order.slice("seat:".length);
  const lastColon = rest.lastIndexOf(":");
  if (lastColon <= 0 || lastColon >= rest.length - 1) return null;
  return {
    parentSessionId: rest.slice(0, lastColon),
    seatId: rest.slice(lastColon + 1),
  };
}

async function verifyLicenceDetails(
  key: string,
): Promise<{ valid: true; claims: VerifiedLicenceClaims } | { valid: false; revoked?: boolean }> {
  const trimmed = key.trim();
  if (!trimmed || trimmed.length > 10_000) return { valid: false };
  const result = await runStubhead(["licence", "verify", trimmed], SITE_DIR, 15_000);
  if (result.exitCode !== 0) return { valid: false };

  const payload = parseVerifiedLicencePayload(trimmed);
  if (!payload) return { valid: false };

  // Check revocation state in SQLite (both by exact key and by order / seat hierarchy)
  const dbLicenceByKey = dbGetLicenceByKey(trimmed);
  if (dbLicenceByKey && dbLicenceByKey.status !== "active") {
    return { valid: false, revoked: true };
  }

  const dbSeatByKey = dbGetSeatByKey(trimmed);
  if (dbSeatByKey) {
    if (dbSeatByKey.status !== "active") return { valid: false, revoked: true };
    const parent = dbGetLicenceBySession(dbSeatByKey.parentSessionId);
    if (parent && parent.status !== "active") return { valid: false, revoked: true };
  }

  const seatOrder = parseSeatOrder(payload.order);
  if (seatOrder) {
    const dbSeatById = dbGetSeatById(seatOrder.seatId);
    if (dbSeatById && dbSeatById.status !== "active") return { valid: false, revoked: true };
    const parent = dbGetLicenceBySession(seatOrder.parentSessionId);
    if (parent && parent.status !== "active") return { valid: false, revoked: true };
  } else if (payload.order) {
    const dbLicenceByOrder = dbGetLicenceBySession(payload.order);
    if (dbLicenceByOrder && dbLicenceByOrder.status !== "active") {
      return { valid: false, revoked: true };
    }
  }

  const isSeat = Boolean(seatOrder || dbSeatByKey);
  const claims: VerifiedLicenceClaims = {
    key: trimmed,
    email: payload.email,
    tier: payload.tier,
    seats: payload.seats,
    expiresAt: payload.exp,
    order: payload.order,
    isSeat,
    ...(seatOrder
      ? { parentSessionId: seatOrder.parentSessionId, seatId: seatOrder.seatId }
      : dbSeatByKey
        ? { parentSessionId: dbSeatByKey.parentSessionId, seatId: dbSeatByKey.id }
        : {}),
  };
  return { valid: true, claims };
}

async function authenticateRequest(request: Request, missingStatus = 401): Promise<AuthResult> {
  const key = extractLicenceKey(request);
  if (!key) {
    return {
      ok: false,
      status: missingStatus,
      code: "LICENCE_REQUIRED",
      error: "A valid licence is required for this action.",
    };
  }
  try {
    const checked = await verifyLicenceDetails(key);
    if (!checked.valid) {
      if (checked.revoked) {
        return {
          ok: false,
          status: 403,
          code: "LICENCE_REVOKED",
          error: "This licence key has been revoked.",
          revoked: true,
        };
      }
      return {
        ok: false,
        status: missingStatus,
        code: "LICENCE_REQUIRED",
        error: "A valid licence is required for this action.",
      };
    }
    return { ok: true, claims: checked.claims };
  } catch (error) {
    if (error instanceof Error && error.message === "CLI_CONCURRENCY_LIMIT") {
      return { ok: false, status: 503, code: "AT_CAPACITY", error: "The workbench is at capacity. Try again shortly." };
    }
    return {
      ok: false,
      status: 503,
      code: "VERIFICATION_UNAVAILABLE",
      error: "Licence verification is temporarily unavailable.",
    };
  }
}

async function signAndVerifyLicence(payload: LicencePayload): Promise<string> {
  const payloadJson = JSON.stringify(payload);
  const keyPath = Bun.env.STUBHEAD_SIGNING_KEY_PATH || join(homedir(), ".config", "stubhead", "licence-signing.pem");
  const privateKeyPem = Bun.env.STUBHEAD_SIGNING_KEY_PEM || (await Bun.file(keyPath).text());
  const privateKey = createPrivateKey(privateKeyPem);
  const signature = signBytes(null, Buffer.from(payloadJson, "utf8"), privateKey).toString("base64url");
  const key = `SBH1.${Buffer.from(payloadJson, "utf8").toString("base64url")}.${signature}`;
  const verified = await runStubhead(["licence", "verify", key], SITE_DIR, 15_000);
  if (verified.exitCode !== 0) throw new Error("The issued key failed Stubhead verification.");
  return key;
}

async function createLicence(sessionId: string, email: string, tier: Tier, options: LicenceIssueOptions = {}): Promise<StoredLicence> {
  const existing = dbGetLicenceBySession(sessionId);
  if (existing && !options.renew) {
    const needsMetaUpdate =
      (options.subscriptionId && options.subscriptionId !== existing.subscriptionId) ||
      (options.customerId && options.customerId !== existing.customerId);
    if (needsMetaUpdate) {
      const updated: StoredLicence = {
        ...existing,
        ...(options.subscriptionId ? { subscriptionId: options.subscriptionId } : {}),
        ...(options.customerId ? { customerId: options.customerId } : {}),
        updatedAt: Math.floor(Date.now() / 1000),
      };
      dbUpsertLicence(updated);
      return updated;
    }
    return existing;
  }

  const pending = licenceIssuance.get(sessionId);
  if (pending) {
    await pending;
    if (!options.renew) {
      const refreshed = dbGetLicenceBySession(sessionId);
      if (refreshed) return refreshed;
    }
    return createLicence(sessionId, email, tier, options);
  }

  const operation = (async () => {
    const previous = dbGetLicenceBySession(sessionId);
    if (previous && !options.renew) return previous;
    const nowSec = Math.floor(Date.now() / 1000);
    const payload: LicencePayload = {
      email,
      exp: nowSec + 366 * 24 * 60 * 60,
      iat: nowSec,
      order: sessionId,
      product: "stubhead",
      seats: plans[tier].seats,
      tier,
      v: 1,
    };
    const key = await signAndVerifyLicence(payload);
    const record: StoredLicence = {
      sessionId,
      email,
      tier,
      key,
      expiresAt: payload.exp,
      ...(options.subscriptionId
        ? { subscriptionId: options.subscriptionId }
        : previous?.subscriptionId
          ? { subscriptionId: previous.subscriptionId }
          : {}),
      ...(options.customerId
        ? { customerId: options.customerId }
        : previous?.customerId
          ? { customerId: previous.customerId }
          : {}),
      seatsLimit: plans[tier].seats,
      status: "active",
      createdAt: previous?.createdAt ?? nowSec,
      updatedAt: nowSec,
    };
    dbUpsertLicence(record);
    return record;
  })();

  licenceIssuance.set(sessionId, operation);
  try {
    return await operation;
  } finally {
    licenceIssuance.delete(sessionId);
  }
}

// ── Syntax Execution, Export & Batch ─────────────────────────────────────────

function parseOutputFormat(value: unknown, fallback: OutputFormat = "csv"): OutputFormat | null {
  if (value === undefined || value === null || value === "") return fallback;
  if (value === "csv" || value === "html" || value === "both") return value;
  return null;
}

async function executeSyntaxOnDataset(
  directory: string,
  datasetPath: string,
  userSyntax: string,
  format: OutputFormat,
): Promise<{ csv: string; html: string | null; exitCode: number | null; stderr: string }> {
  const scriptPath = join(directory, `script-${randomUUID()}.sps`);
  await Bun.write(scriptPath, userSyntax);
  try {
    if (format === "html") {
      const res = await runStubhead(["run", scriptPath, "--data", datasetPath, "--html"], directory);
      return { csv: "", html: res.stdout, exitCode: res.exitCode, stderr: hostedMessage(res.stderr) };
    }
    const csvRes = await runStubhead(["run", scriptPath, "--data", datasetPath], directory);
    if (format === "csv" || csvRes.exitCode !== 0) {
      return { csv: csvRes.stdout, html: null, exitCode: csvRes.exitCode, stderr: hostedMessage(csvRes.stderr) };
    }
    const htmlRes = await runStubhead(["run", scriptPath, "--data", datasetPath, "--html"], directory);
    return {
      csv: csvRes.stdout,
      html: htmlRes.exitCode === 0 ? htmlRes.stdout : null,
      exitCode: csvRes.exitCode,
      stderr: hostedMessage(csvRes.stderr || htmlRes.stderr),
    };
  } finally {
    await rm(scriptPath, { force: true }).catch(() => {});
  }
}

async function runSyntax(request: Request): Promise<Response> {
  const parsedBody = await readJsonCapped(request, MAX_JSON_BODY_BYTES);
  if (!parsedBody.ok) return parsedBody.response;
  const payload = parsedBody.data;
  if (!isObject(payload) || typeof payload.datasetId !== "string" || typeof payload.syntax !== "string") {
    return json({ error: "A datasetId and syntax string are required." }, 400);
  }
  const format = parseOutputFormat(payload.format, "csv");
  if (!format) return json({ error: "Format must be csv, html, or both." }, 400);

  const datasetId = payload.datasetId;
  const userSyntax = payload.syntax;
  if (new TextEncoder().encode(userSyntax).byteLength > MAX_SYNTAX_BYTES) {
    return json({ error: "Syntax is limited to 512 KB." }, 413);
  }
  const record = datasets.get(datasetId);
  if (!record || record.expiresAt <= Date.now()) {
    if (record) await removeDataset(record.id);
    return json({ error: "This dataset has expired. Load it again to continue." }, 404);
  }

  if (!record.isDemo) {
    const auth = await authenticateRequest(request, 402);
    if (!auth.ok) {
      return json(
        {
          error: auth.revoked
            ? "This licence has been revoked."
            : "A valid licence is required to run syntax on an uploaded dataset.",
          code: auth.code,
        },
        auth.status,
      );
    }
  }

  try {
    const result = await executeSyntaxOnDataset(record.directory, join(record.directory, "dataset.sav"), userSyntax, format);
    if (format === "csv") {
      return json({ csv: result.csv, exitCode: result.exitCode, stderr: result.stderr });
    }
    return json({ csv: result.csv, html: result.html, exitCode: result.exitCode, stderr: result.stderr });
  } catch (error) {
    if (error instanceof Error && error.message === "STUBHEAD_TIMEOUT") {
      return json({ csv: "", html: null, exitCode: null, stderr: "Run exceeded the 30-second time limit." });
    }
    if (error instanceof Error && error.message === "CLI_OUTPUT_LIMIT") {
      return json({ error: "Analysis output exceeded the 20 MB safety limit." }, 413);
    }
    if (error instanceof Error && error.message === "CLI_CONCURRENCY_LIMIT") {
      return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
    }
    return json({ error: "Stubhead could not start the analysis." }, 500);
  }
}

async function exportRun(request: Request): Promise<Response> {
  const parsedBody = await readJsonCapped(request, MAX_JSON_BODY_BYTES);
  if (!parsedBody.ok) return parsedBody.response;
  const payload = parsedBody.data;
  if (!isObject(payload) || typeof payload.datasetId !== "string" || typeof payload.syntax !== "string") {
    return json({ error: "A datasetId and syntax string are required." }, 400);
  }
  const format = payload.format;
  if (format !== "xlsx" && format !== "spv" && format !== "pdf" && format !== "html" && format !== "csv") {
    return json({ error: "Format must be xlsx, spv, pdf, html, or csv." }, 400);
  }
  const userSyntax = payload.syntax;
  if (new TextEncoder().encode(userSyntax).byteLength > MAX_SYNTAX_BYTES) {
    return json({ error: "Syntax is limited to 512 KB." }, 413);
  }
  const record = datasets.get(payload.datasetId);
  if (!record || record.expiresAt <= Date.now()) {
    if (record) await removeDataset(record.id);
    return json({ error: "This dataset has expired. Load it again to continue." }, 404);
  }
  if (!record.isDemo) {
    const auth = await authenticateRequest(request, 402);
    if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);
  }

  const runId = randomUUID();
  const scriptPath = join(record.directory, `export-${runId}.sps`);
  const outPath = join(record.directory, `export-${runId}.${format}`);
  await Bun.write(scriptPath, userSyntax);
  try {
    const datasetPath = join(record.directory, "dataset.sav");
    if (format === "csv" || format === "html") {
      const args = ["run", scriptPath, "--data", datasetPath, ...(format === "html" ? ["--html"] : [])];
      const res = await runStubhead(args, record.directory);
      if (res.exitCode !== 0) return json({ error: hostedMessage(res.stderr).trim() || "Export failed." }, 422);
      const mime = format === "html" ? "text/html; charset=utf-8" : "text/csv; charset=utf-8";
      return new Response(res.stdout, {
        headers: {
          "Content-Type": mime,
          "Content-Disposition": `attachment; filename="stubhead-output.${format}"`,
          "Cache-Control": "no-store",
          "X-Content-Type-Options": "nosniff",
        },
      });
    }
    const flag = format === "xlsx" ? "--xlsx" : format === "spv" ? "--spv" : "--pdf";
    const res = await runStubhead(["run", scriptPath, "--data", datasetPath, flag, outPath], record.directory);
    if (res.exitCode !== 0) return json({ error: hostedMessage(res.stderr).trim() || "Export failed." }, 422);
    const bytes = await Bun.file(outPath).arrayBuffer();
    const mime =
      format === "xlsx"
        ? "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        : format === "pdf"
          ? "application/pdf"
          : "application/octet-stream";
    return new Response(bytes, {
      headers: {
        "Content-Type": mime,
        "Content-Disposition": `attachment; filename="stubhead-output.${format}"`,
        "Cache-Control": "no-store",
        "X-Content-Type-Options": "nosniff",
      },
    });
  } catch (error) {
    if (error instanceof Error && error.message === "STUBHEAD_TIMEOUT") {
      return json({ error: "Export exceeded the 30-second time limit." }, 504);
    }
    if (error instanceof Error && error.message === "CLI_CONCURRENCY_LIMIT") {
      return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
    }
    return json({ error: "Export failed." }, 500);
  } finally {
    await rm(scriptPath, { force: true }).catch(() => {});
    await rm(outPath, { force: true }).catch(() => {});
  }
}

async function createBatchJob(request: Request): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const ownerEmail = auth.claims.email.toLowerCase();
  const contentType = (request.headers.get("content-type") || "").toLowerCase();

  let tempDirToClean: string | null = null;
  let workingDir = "";
  let datasetPath = "";
  let datasetFilename = "";
  let userSyntax = "";
  let format: OutputFormat = "csv";

  try {
    if (contentType.startsWith("multipart/form-data;")) {
      const contentLength = Number(request.headers.get("content-length") || 0);
      const maxRequestBytes = MAX_UPLOAD_BYTES + MAX_MULTIPART_OVERHEAD_BYTES;
      if (contentLength > maxRequestBytes) return json({ error: "Upload exceeds the 100 MB limit." }, 413);
      const body = await readBodyCapped(request.body, maxRequestBytes);
      if (!body) return json({ error: "Upload exceeds the 100 MB limit." }, 413);
      let form: FormData;
      try {
        form = await new Request(request.url, {
          method: "POST",
          headers: { "content-type": request.headers.get("content-type") || "" },
          body,
        }).formData();
      } catch {
        return json({ error: "Invalid multipart form data." }, 400);
      }
      const checkedFile = validateUploadedFile(form.get("file"));
      if (!checkedFile.ok) return checkedFile.response;
      const syntaxField = form.get("syntax");
      if (typeof syntaxField !== "string" || !syntaxField.trim()) {
        return json({ error: "A non-empty syntax string is required." }, 400);
      }
      if (new TextEncoder().encode(syntaxField).byteLength > MAX_SYNTAX_BYTES) {
        return json({ error: "Syntax is limited to 512 KB." }, 413);
      }
      const parsedFmt = parseOutputFormat(form.get("format"), "csv");
      if (!parsedFmt) return json({ error: "Format must be csv, html, or both." }, 400);

      tempDirToClean = await createDatasetTempDir();
      workingDir = tempDirToClean;
      datasetPath = join(workingDir, "dataset.sav");
      await Bun.write(datasetPath, checkedFile.file);
      datasetFilename = checkedFile.file.name;
      userSyntax = syntaxField;
      format = parsedFmt;
    } else {
      const parsedBody = await readJsonCapped(request, MAX_JSON_BODY_BYTES);
      if (!parsedBody.ok) return parsedBody.response;
      const payload = parsedBody.data;
      if (!isObject(payload) || typeof payload.datasetId !== "string" || typeof payload.syntax !== "string" || !payload.syntax.trim()) {
        return json({ error: "A datasetId and non-empty syntax string are required." }, 400);
      }
      if (new TextEncoder().encode(payload.syntax).byteLength > MAX_SYNTAX_BYTES) {
        return json({ error: "Syntax is limited to 512 KB." }, 413);
      }
      const parsedFmt = parseOutputFormat(payload.format, "csv");
      if (!parsedFmt) return json({ error: "Format must be csv, html, or both." }, 400);

      const record = datasets.get(payload.datasetId);
      if (!record || record.expiresAt <= Date.now()) {
        if (record) await removeDataset(record.id);
        return json({ error: "This dataset has expired. Load it again to continue." }, 404);
      }
      workingDir = record.directory;
      datasetPath = join(record.directory, "dataset.sav");
      datasetFilename = record.filename;
      userSyntax = payload.syntax;
      format = parsedFmt;
    }

    const jobId = randomUUID();
    const createdAt = Math.floor(Date.now() / 1000);
    let execResult: { csv: string; html: string | null; exitCode: number | null; stderr: string };
    try {
      execResult = await executeSyntaxOnDataset(workingDir, datasetPath, userSyntax, format);
    } catch (error) {
      if (error instanceof Error && error.message === "STUBHEAD_TIMEOUT") {
        execResult = { csv: "", html: null, exitCode: null, stderr: "Run exceeded the 30-second time limit." };
      } else if (error instanceof Error && error.message === "CLI_OUTPUT_LIMIT") {
        return json({ error: "Analysis output exceeded the 20 MB safety limit." }, 413);
      } else if (error instanceof Error && error.message === "CLI_CONCURRENCY_LIMIT") {
        return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
      } else {
        return json({ error: "Stubhead could not start the batch analysis." }, 500);
      }
    }

    const completedAt = Math.floor(Date.now() / 1000);
    const status = execResult.exitCode === 0 ? "completed" : "failed";
    const outputCsv = format === "html" ? null : execResult.csv;
    const outputHtml = execResult.html;

    db.prepare(`
      INSERT INTO batch_jobs (
        id, owner_email, status, dataset_filename, syntax, format,
        output_csv, output_html, exit_code, stderr, created_at, completed_at
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    `).run(
      jobId,
      ownerEmail,
      status,
      datasetFilename,
      userSyntax,
      format,
      outputCsv,
      outputHtml,
      execResult.exitCode,
      execResult.stderr,
      createdAt,
      completedAt,
    );

    return json(
      {
        id: jobId,
        status,
        datasetFilename,
        format,
        exitCode: execResult.exitCode,
        csv: outputCsv,
        html: outputHtml,
        stderr: execResult.stderr,
        createdAt,
        completedAt,
      },
      201,
    );
  } finally {
    if (tempDirToClean) {
      await rm(tempDirToClean, { recursive: true, force: true }).catch(() => {});
    }
  }
}

async function listBatchJobs(request: Request): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const ownerEmail = auth.claims.email.toLowerCase();
  const rows = db
    .query<BatchJobRow, [string]>(
      `SELECT id, owner_email, status, dataset_filename, syntax, format,
              NULL AS output_csv, NULL AS output_html, exit_code, NULL AS stderr,
              created_at, completed_at
       FROM batch_jobs
       WHERE owner_email = ?
       ORDER BY created_at DESC
       LIMIT 50`,
    )
    .all(ownerEmail);

  return json({
    jobs: rows.map((row) => ({
      id: row.id,
      status: row.status,
      datasetFilename: row.dataset_filename,
      format: row.format,
      exitCode: row.exit_code,
      createdAt: row.created_at,
      completedAt: row.completed_at,
    })),
  });
}

async function getBatchJob(request: Request, jobId: string): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const ownerEmail = auth.claims.email.toLowerCase();
  const row = db
    .query<BatchJobRow, [string, string]>("SELECT * FROM batch_jobs WHERE id = ? AND owner_email = ?")
    .get(jobId, ownerEmail);
  if (!row) return json({ error: "Batch job not found." }, 404);
  const job = mapBatchJobRow(row);
  return json({
    id: job.id,
    status: job.status,
    datasetFilename: job.datasetFilename,
    syntax: job.syntax,
    format: job.format,
    exitCode: job.exitCode,
    csv: job.outputCsv,
    html: job.outputHtml,
    stderr: job.stderr,
    createdAt: job.createdAt,
    completedAt: job.completedAt,
  });
}

// ── Account / Activation Endpoints ───────────────────────────────────────────

async function handleMe(request: Request): Promise<Response> {
  const key = extractLicenceKey(request);
  if (!key) return json({ authenticated: false });
  try {
    const checked = await verifyLicenceDetails(key);
    if (!checked.valid) {
      return json({ authenticated: false, ...(checked.revoked ? { revoked: true } : {}) });
    }
    const { claims } = checked;
    return json({
      authenticated: true,
      email: claims.email,
      tier: claims.tier,
      seats: claims.seats,
      expiresAt: claims.expiresAt,
      isSeat: claims.isSeat,
    });
  } catch {
    return json({ authenticated: false });
  }
}

async function handleActivate(request: Request): Promise<Response> {
  const parsedBody = await readJsonCapped(request, 32 * 1024);
  if (!parsedBody.ok) return parsedBody.response;
  const payload = parsedBody.data;
  if (!isObject(payload) || typeof payload.key !== "string" || !payload.key.trim()) {
    return json({ error: "Provide a valid SBH1 licence key." }, 400);
  }
  const key = payload.key.trim();
  try {
    const checked = await verifyLicenceDetails(key);
    if (!checked.valid) {
      if (checked.revoked) {
        return json({ error: "This licence key has been revoked.", code: "LICENCE_REVOKED" }, 403);
      }
      return json({ error: "Invalid or expired licence key.", code: "INVALID_LICENCE" }, 401);
    }
    const { claims } = checked;
    return json(
      {
        authenticated: true,
        email: claims.email,
        tier: claims.tier,
        seats: claims.seats,
        expiresAt: claims.expiresAt,
        isSeat: claims.isSeat,
      },
      200,
      { "Set-Cookie": buildLicenceCookie(claims.key, claims.expiresAt, request) },
    );
  } catch (error) {
    if (error instanceof Error && error.message === "CLI_CONCURRENCY_LIMIT") {
      return json({ error: "The workbench is at capacity. Try again shortly." }, 503);
    }
    return json({ error: "Licence verification is temporarily unavailable." }, 503);
  }
}

function handleLogout(request: Request): Response {
  return json({ authenticated: false }, 200, { "Set-Cookie": clearLicenceCookie(request) });
}

// ── Team Seats Management ────────────────────────────────────────────────────

async function requireTeamParent(
  request: Request,
): Promise<
  | { ok: true; claims: VerifiedLicenceClaims; parentSessionId: string; seatsLimit: number }
  | { ok: false; response: Response }
> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return { ok: false, response: json({ error: auth.error, code: auth.code }, auth.status) };
  const { claims } = auth;
  if (claims.isSeat) {
    return {
      ok: false,
      response: json({ error: "Team seats can only be managed by the primary Team or Site licence holder." }, 403),
    };
  }
  if (claims.tier !== "team" && claims.tier !== "site") {
    return {
      ok: false,
      response: json({ error: "Team seat management requires an active Team or Site licence." }, 403),
    };
  }
  const dbParent = (claims.order ? dbGetLicenceBySession(claims.order) : null) || dbGetLicenceByKey(claims.key);
  const parentSessionId = dbParent?.sessionId || claims.order || claims.key;
  const seatsLimit = dbParent ? dbParent.seatsLimit : plans[claims.tier].seats;
  return { ok: true, claims, parentSessionId, seatsLimit };
}

async function listTeamSeats(request: Request): Promise<Response> {
  const parent = await requireTeamParent(request);
  if (!parent.ok) return parent.response;

  const seats = dbListSeatsForParent(parent.parentSessionId);
  const activeCount = seats.filter((s) => s.status === "active").length;
  const remaining = parent.seatsLimit === 0 ? null : Math.max(0, parent.seatsLimit - activeCount);
  return json({
    tier: parent.claims.tier,
    seatsLimit: parent.seatsLimit,
    activeCount,
    remaining,
    seats: seats.map((s) => ({
      id: s.id,
      email: s.seatEmail,
      key: s.key,
      expiresAt: s.expiresAt,
      status: s.status,
      createdAt: s.createdAt,
      revokedAt: s.revokedAt,
    })),
  });
}

async function createTeamSeat(request: Request): Promise<Response> {
  const parent = await requireTeamParent(request);
  if (!parent.ok) return parent.response;

  const parsedBody = await readJsonCapped(request, 16 * 1024);
  if (!parsedBody.ok) return parsedBody.response;
  const payload = parsedBody.data;
  if (!isObject(payload) || !isValidEmail(payload.email)) {
    return json({ error: "Provide a valid email address for the team seat." }, 400);
  }
  const seatEmail = payload.email.trim();

  const activeCount = dbCountActiveSeats(parent.parentSessionId);
  if (parent.seatsLimit > 0 && activeCount >= parent.seatsLimit) {
    return json(
      { error: `All ${parent.seatsLimit} seats are in use. Revoke a seat before adding another.`, code: "SEAT_LIMIT_REACHED" },
      409,
    );
  }

  const seatId = randomUUID();
  const nowSec = Math.floor(Date.now() / 1000);
  const seatPayload: LicencePayload = {
    email: seatEmail,
    exp: parent.claims.expiresAt,
    iat: nowSec,
    order: `seat:${parent.parentSessionId}:${seatId}`,
    product: "stubhead",
    seats: 1,
    tier: parent.claims.tier,
    v: 1,
  };

  let seatKey: string;
  try {
    seatKey = await signAndVerifyLicence(seatPayload);
  } catch {
    return json({ error: "Could not issue a signed seat key right now." }, 500);
  }

  // Re-check seat count atomically in a transaction right before insert
  let limitExceeded = false;
  const insertTx = db.transaction(() => {
    const currentActive = dbCountActiveSeats(parent.parentSessionId);
    if (parent.seatsLimit > 0 && currentActive >= parent.seatsLimit) {
      limitExceeded = true;
      return;
    }
    dbInsertTeamSeat({
      id: seatId,
      parentSessionId: parent.parentSessionId,
      seatEmail,
      key: seatKey,
      expiresAt: parent.claims.expiresAt,
      status: "active",
      createdAt: nowSec,
      revokedAt: null,
    });
  });
  insertTx();

  if (limitExceeded) {
    return json(
      { error: `All ${parent.seatsLimit} seats are in use. Revoke a seat before adding another.`, code: "SEAT_LIMIT_REACHED" },
      409,
    );
  }

  return json(
    {
      id: seatId,
      email: seatEmail,
      key: seatKey,
      expiresAt: parent.claims.expiresAt,
      status: "active",
      createdAt: nowSec,
    },
    201,
  );
}

async function deleteTeamSeat(request: Request, seatId: string): Promise<Response> {
  const parent = await requireTeamParent(request);
  if (!parent.ok) return parent.response;

  const revokedAt = dbRevokeTeamSeat(seatId, parent.parentSessionId);
  if (revokedAt === null) return json({ error: "Team seat not found." }, 404);
  return json({ id: seatId, status: "revoked", revokedAt });
}

// ── Saved Projects ───────────────────────────────────────────────────────────

async function listProjects(request: Request): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const ownerEmail = auth.claims.email.toLowerCase();
  const rows = db
    .query<ProjectRow, [string]>("SELECT * FROM projects WHERE owner_email = ? ORDER BY updated_at DESC")
    .all(ownerEmail)
    .map(mapProjectRow);

  return json({
    projects: rows.map((p) => ({
      id: p.id,
      name: p.name,
      syntax: p.syntax,
      datasetFilename: p.datasetFilename,
      createdAt: p.createdAt,
      updatedAt: p.updatedAt,
    })),
  });
}

async function createProject(request: Request): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const parsedBody = await readJsonCapped(request, MAX_JSON_BODY_BYTES);
  if (!parsedBody.ok) return parsedBody.response;
  const payload = parsedBody.data;
  if (!isObject(payload) || typeof payload.name !== "string" || typeof payload.syntax !== "string") {
    return json({ error: "A project name and syntax string are required." }, 400);
  }
  const name = payload.name.trim();
  if (!name || name.length > 200) return json({ error: "Project name must be between 1 and 200 characters." }, 400);
  if (new TextEncoder().encode(payload.syntax).byteLength > MAX_SYNTAX_BYTES) {
    return json({ error: "Syntax is limited to 512 KB." }, 413);
  }
  let datasetFilename: string | null = null;
  if (payload.datasetFilename !== undefined && payload.datasetFilename !== null) {
    if (typeof payload.datasetFilename !== "string" || payload.datasetFilename.length > 255) {
      return json({ error: "Invalid datasetFilename." }, 400);
    }
    datasetFilename = payload.datasetFilename.trim() || null;
  }

  const ownerEmail = auth.claims.email.toLowerCase();
  const countRow = db
    .query<{ count: number }, [string]>("SELECT COUNT(*) AS count FROM projects WHERE owner_email = ?")
    .get(ownerEmail);
  if ((countRow?.count ?? 0) >= MAX_PROJECTS_PER_OWNER) {
    return json({ error: `You can save up to ${MAX_PROJECTS_PER_OWNER} projects.` }, 409);
  }

  const id = randomUUID();
  const nowSec = Math.floor(Date.now() / 1000);
  db.prepare(`
    INSERT INTO projects (id, owner_email, name, syntax, dataset_filename, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?)
  `).run(id, ownerEmail, name, payload.syntax, datasetFilename, nowSec, nowSec);

  return json({ id, name, syntax: payload.syntax, datasetFilename, createdAt: nowSec, updatedAt: nowSec }, 201);
}

async function getProject(request: Request, projectId: string): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const ownerEmail = auth.claims.email.toLowerCase();
  const row = db
    .query<ProjectRow, [string, string]>("SELECT * FROM projects WHERE id = ? AND owner_email = ?")
    .get(projectId, ownerEmail);
  if (!row) return json({ error: "Project not found." }, 404);
  const p = mapProjectRow(row);
  return json({
    id: p.id,
    name: p.name,
    syntax: p.syntax,
    datasetFilename: p.datasetFilename,
    createdAt: p.createdAt,
    updatedAt: p.updatedAt,
  });
}

async function updateProject(request: Request, projectId: string): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const ownerEmail = auth.claims.email.toLowerCase();
  const existingRow = db
    .query<ProjectRow, [string, string]>("SELECT * FROM projects WHERE id = ? AND owner_email = ?")
    .get(projectId, ownerEmail);
  if (!existingRow) return json({ error: "Project not found." }, 404);

  const parsedBody = await readJsonCapped(request, MAX_JSON_BODY_BYTES);
  if (!parsedBody.ok) return parsedBody.response;
  const payload = parsedBody.data;
  if (!isObject(payload)) return json({ error: "Request body must be a JSON object." }, 400);

  let nextName = existingRow.name;
  if (payload.name !== undefined) {
    if (typeof payload.name !== "string" || !payload.name.trim() || payload.name.trim().length > 200) {
      return json({ error: "Project name must be between 1 and 200 characters." }, 400);
    }
    nextName = payload.name.trim();
  }
  let nextSyntax = existingRow.syntax;
  if (payload.syntax !== undefined) {
    if (typeof payload.syntax !== "string") return json({ error: "Syntax must be a string." }, 400);
    if (new TextEncoder().encode(payload.syntax).byteLength > MAX_SYNTAX_BYTES) {
      return json({ error: "Syntax is limited to 512 KB." }, 413);
    }
    nextSyntax = payload.syntax;
  }
  let nextDatasetFilename = existingRow.dataset_filename;
  if (payload.datasetFilename !== undefined) {
    if (payload.datasetFilename === null) {
      nextDatasetFilename = null;
    } else if (typeof payload.datasetFilename === "string" && payload.datasetFilename.length <= 255) {
      nextDatasetFilename = payload.datasetFilename.trim() || null;
    } else {
      return json({ error: "Invalid datasetFilename." }, 400);
    }
  }

  const nowSec = Math.floor(Date.now() / 1000);
  db.prepare(`
    UPDATE projects
    SET name = ?, syntax = ?, dataset_filename = ?, updated_at = ?
    WHERE id = ? AND owner_email = ?
  `).run(nextName, nextSyntax, nextDatasetFilename, nowSec, projectId, ownerEmail);

  return json({
    id: projectId,
    name: nextName,
    syntax: nextSyntax,
    datasetFilename: nextDatasetFilename,
    createdAt: existingRow.created_at,
    updatedAt: nowSec,
  });
}

async function deleteProject(request: Request, projectId: string): Promise<Response> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);

  const ownerEmail = auth.claims.email.toLowerCase();
  const res = db.prepare("DELETE FROM projects WHERE id = ? AND owner_email = ?").run(projectId, ownerEmail);
  if (res.changes === 0) return json({ error: "Project not found." }, 404);
  return json({ deleted: true, id: projectId });
}

// ── Stripe Checkout & Webhooks ───────────────────────────────────────────────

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

function stripeReference(value: unknown): string | null {
  if (typeof value === "string") return value;
  if (isObject(value) && typeof value.id === "string") return value.id;
  return null;
}

function tierFromCheckoutSession(session: Record<string, unknown>): Tier | null {
  if ("line_items" in session) {
    if (!isObject(session.line_items) || !Array.isArray(session.line_items.data)) return null;
    const items: unknown[] = session.line_items.data;
    if (items.length !== 1 || !isObject(items[0]) || items[0].quantity !== 1 || !("price" in items[0])) return null;
    const priceId = stripeReference(items[0].price);
    return priceId ? checkoutTierForPrice(priceId) : null;
  }
  if (typeof session.payment_link === "string") return tierForPaymentLink(session.payment_link);
  return null;
}

function emailFromStripeObject(value: Record<string, unknown>): string | null {
  let email: unknown;
  if (isObject(value.customer_details) && typeof value.customer_details.email === "string") {
    email = value.customer_details.email;
  }
  if (typeof email !== "string" && typeof value.customer_email === "string") email = value.customer_email;
  if (typeof email !== "string" && isObject(value.billing_details) && typeof value.billing_details.email === "string") {
    email = value.billing_details.email;
  }
  if (typeof email !== "string" && typeof value.receipt_email === "string") email = value.receipt_email;
  if (!isValidEmail(email)) return null;
  return email.trim();
}

function paidCheckout(session: Record<string, unknown>): boolean {
  return session.payment_status === "paid";
}

function tierFromInvoice(invoice: Record<string, unknown>): Tier | null {
  if (!isObject(invoice.lines) || !Array.isArray(invoice.lines.data)) return null;
  if (invoice.lines.has_more === true) return null;
  const lines: unknown[] = invoice.lines.data;
  const tiers = new Set<Tier>();
  for (const line of lines) {
    if (!isObject(line)) return null;
    let priceId: string | null = "price" in line ? stripeReference(line.price) : null;
    if (
      !priceId &&
      isObject(line.pricing) &&
      isObject(line.pricing.price_details) &&
      "price" in line.pricing.price_details
    ) {
      priceId = stripeReference(line.pricing.price_details.price);
    }
    if (!priceId) return null;
    const tier = checkoutTierForPrice(priceId);
    if (!tier) return null;
    tiers.add(tier);
  }
  return tiers.size === 1 ? [...tiers][0] : null;
}

function tierFromSubscription(subscription: Record<string, unknown>): Tier | null {
  if (!isObject(subscription.items) || !Array.isArray(subscription.items.data)) return null;
  const items: unknown[] = subscription.items.data;
  const tiers = new Set<Tier>();
  for (const item of items) {
    if (!isObject(item)) return null;
    const priceId = "price" in item ? stripeReference(item.price) : null;
    if (!priceId) return null;
    const tier = checkoutTierForPrice(priceId);
    if (!tier) return null;
    tiers.add(tier);
  }
  return tiers.size === 1 ? [...tiers][0] : null;
}

function invoiceSubscriptionId(invoice: Record<string, unknown>): string | null {
  if ("subscription" in invoice) return stripeReference(invoice.subscription);
  if (isObject(invoice.parent) && isObject(invoice.parent.subscription_details) && "subscription" in invoice.parent.subscription_details) {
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
  if (parsed.payment_status !== "paid" || !isObject(parsed.line_items) || !Array.isArray(parsed.line_items.data)) return null;
  const items: unknown[] = parsed.line_items.data;
  if (items.length !== 1 || !isObject(items[0]) || !isObject(items[0].price) || typeof items[0].price.id !== "string") return null;
  if (items[0].quantity !== 1) return null;
  const tier = checkoutTierForPrice(items[0].price.id);
  if (!tier) return null;
  const email = emailFromStripeObject(parsed);
  if (!email) return null;
  return { email, tier };
}

async function pause(ms: number): Promise<void> {
  const { promise, resolve: done } = Promise.withResolvers<void>();
  setTimeout(done, ms);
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
    const sessionId = typeof data.id === "string" ? data.id : null;
    const tier = paidCheckout(data) ? tierFromCheckoutSession(data) : null;
    const email = emailFromStripeObject(data);
    if (sessionId && /^cs_(?:test|live)_[A-Za-z0-9]+$/.test(sessionId) && tier && email) {
      const subscriptionId = "subscription" in data ? stripeReference(data.subscription) || undefined : undefined;
      const customerId = "customer" in data ? stripeReference(data.customer) || undefined : undefined;
      const existed = dbGetLicenceBySession(sessionId) !== null;
      const issued = await createLicence(sessionId, email, tier, { subscriptionId, customerId });
      if (!existed) {
        try {
          await sendLicenceEmail({
            to: issued.email,
            tier: issued.tier,
            tierName: plans[issued.tier].name,
            tierPrice: plans[issued.tier].price,
            licenceKey: issued.key,
            expiresAt: issued.expiresAt,
            sessionId: issued.sessionId,
            reason: "checkout",
            publicOrigin: Bun.env.STUBHEAD_PUBLIC_ORIGIN || "https://stubhead.com",
          });
        } catch (err) {
          const msg = err instanceof Error ? err.message : "unknown error";
          console.error(`[email] Failed to send checkout receipt for ${issued.sessionId}: ${msg}`);
        }
      }
      outcome = "issued";
    }
  } else if (eventType === "invoice.paid" && isObject(data) && data.billing_reason === "subscription_cycle") {
    const subscriptionId = invoiceSubscriptionId(data);
    const tier = tierFromInvoice(data);
    const customerId = "customer" in data ? stripeReference(data.customer) : null;
    const invoiceEmail = emailFromStripeObject(data);
    const candidates = subscriptionId ? dbGetLicencesBySubscription(subscriptionId) : [];
    const current = candidates.find((licence) => licence.status === "active");
    if (
      current &&
      tier === current.tier &&
      (!invoiceEmail || invoiceEmail.toLowerCase() === current.email.toLowerCase()) &&
      (!customerId || !current.customerId || customerId === current.customerId)
    ) {
      await createLicence(current.sessionId, current.email, current.tier, {
        subscriptionId: subscriptionId || undefined,
        customerId: customerId || undefined,
        renew: true,
      });
      outcome = "renewed";
    }
  } else if (eventType === "charge.refunded" && isObject(data)) {
    const amountRefunded = typeof data.amount_refunded === "number" ? data.amount_refunded : 0;
    const refunded = data.refunded === true;
    if (amountRefunded > 0 || refunded) {
      let targets: StoredLicence[] = [];
      const customerId = "customer" in data ? stripeReference(data.customer) : null;
      if (customerId) targets = dbGetLicencesByCustomer(customerId);

      if (!targets.length && isObject(data.metadata)) {
        const metaSession =
          (typeof data.metadata.session_id === "string" && data.metadata.session_id) ||
          (typeof data.metadata.order === "string" && data.metadata.order) ||
          null;
        if (metaSession) {
          const found = dbGetLicenceBySession(metaSession);
          if (found) targets = [found];
        }
      }

      if (!targets.length) {
        const email = emailFromStripeObject(data);
        if (email) targets = dbGetLicencesByEmail(email);
      }

      const revokedCount = dbRevokeLicencesAndSeats(
        targets.map((t) => t.sessionId),
        "refunded",
      );
      if (revokedCount > 0) outcome = "revoked";
    }
  } else if (eventType === "customer.subscription.deleted" && isObject(data)) {
    const subscriptionId = typeof data.id === "string" ? data.id : null;
    if (subscriptionId) {
      const targets = dbGetLicencesBySubscription(subscriptionId);
      const revokedCount = dbRevokeLicencesAndSeats(
        targets.map((t) => t.sessionId),
        "subscription_canceled",
      );
      if (revokedCount > 0) outcome = "revoked";
    }
  } else if (eventType === "customer.subscription.updated" && isObject(data)) {
    const subscriptionId = typeof data.id === "string" ? data.id : null;
    const status = typeof data.status === "string" ? data.status : null;
    if (subscriptionId && status) {
      const targets = dbGetLicencesBySubscription(subscriptionId);
      if (status === "canceled" || status === "unpaid") {
        const reason = status === "unpaid" ? "subscription_unpaid" : "subscription_canceled";
        const revokedCount = dbRevokeLicencesAndSeats(
          targets.map((t) => t.sessionId),
          reason,
        );
        if (revokedCount > 0) outcome = "revoked";
      } else if (status === "active" && targets.length > 0) {
        const newTier = tierFromSubscription(data);
        const current = targets[0];
        if (newTier && (newTier !== current.tier || current.status !== "active")) {
          const customerId = "customer" in data ? stripeReference(data.customer) || undefined : undefined;
          await createLicence(current.sessionId, current.email, newTier, {
            subscriptionId,
            customerId,
            renew: true,
          });
          outcome = "updated";
        }
      }
    }
  }

  dbRecordProcessedStripeEvent(eventId, eventType, outcome);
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
  if (!isObject(event) || typeof event.id !== "string" || typeof event.type !== "string" || !isObject(event.data) || !("object" in event.data)) {
    return json({ error: "Signed webhook event is incomplete." }, 400);
  }
  if (typeof event.livemode === "boolean" && event.livemode !== stripeLiveMode) {
    return json({ error: "Webhook livemode does not match server mode." }, 400);
  }
  const eventId = event.id;
  if (dbHasProcessedStripeEvent(eventId)) return json({ received: true, duplicate: true });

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

// ── Thanks & Resend Pages ────────────────────────────────────────────────────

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
<body class="licence-page"><div class="page-shell"><header class="masthead thanks-masthead"><a class="brand" href="/" aria-label="Stubhead home"><span class="brand-stamp" aria-hidden="true">S<span>/</span></span><span class="brand-name">stubhead</span></a><p class="eyebrow">ORDER / VERIFIED</p></header><main class="licence-main"><p class="eyebrow"><span class="eyebrow-mark" aria-hidden="true"></span> ${htmlEscape(tier.name.toUpperCase())} · ${htmlEscape(tier.price.toUpperCase())}</p><h1>${htmlEscape(heading)}.<br><em>Your key is ready.</em></h1><p class="licence-intro">A signed ${htmlEscape(tier.name)} licence has been issued for <strong>${htmlEscape(record.email)}</strong>. Keep this key somewhere safe; it also unlocks syntax runs on uploaded files.</p><div class="licence-sheet"><div class="licence-meta"><span>LICENCE KEY / SBH1</span><span>EXPIRES ${htmlEscape(expiry)}</span></div><label class="visually-hidden" for="licence-key">Your Stubhead licence key</label><textarea id="licence-key" readonly spellcheck="false">${htmlEscape(record.key)}</textarea><div class="licence-actions"><button id="copy-licence" class="button button-primary" type="button">Copy key</button><button id="download-licence" class="button button-secondary" type="button">Download .licence</button><span id="licence-feedback" role="status" aria-live="polite"></span></div></div><p class="licence-note">The same key is available again at <a href="/resend?session_id=${encodeURIComponent(record.sessionId)}">your resend page</a>. Manage billing or cancel any time in the <a href="${BILLING_PORTAL_URL}" rel="noopener">Stripe billing portal</a>, or write to <a href="mailto:${SUPPORT_EMAIL}">${SUPPORT_EMAIL}</a>.</p><a class="back-link" href="/">← Return to the workbench</a></main></div></body></html>`;
  return new Response(html, {
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
      "Set-Cookie": buildLicenceCookie(record.key, record.expiresAt, request),
    },
  });
}

function messagePage(status: number, title: string, message: string): Response {
  const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="#f5f2e9"><title>${htmlEscape(title)} — Stubhead</title><link rel="stylesheet" href="/styles.css"></head><body class="licence-page"><div class="page-shell"><header class="masthead thanks-masthead"><a class="brand" href="/" aria-label="Stubhead home"><span class="brand-stamp" aria-hidden="true">S<span>/</span></span><span class="brand-name">stubhead</span></a><p class="eyebrow">CHECKOUT / STATUS</p></header><main class="licence-main"><p class="eyebrow"><span class="eyebrow-mark" aria-hidden="true"></span> NO KEY ISSUED</p><h1>${htmlEscape(title)}.</h1><p class="licence-intro">${htmlEscape(message)}</p><a class="back-link" href="/#pricing">← Review plans</a></main></div></body></html>`;
  return new Response(html, {
    status,
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
    },
  });
}

async function thanks(request: Request, ip: string): Promise<Response> {
  if (!rateAllowed(ip, "thanks", 20)) {
    return messagePage(429, "Please wait a moment", "Too many verification requests came from this connection. Try again in a minute.");
  }
  const sessionId = new URL(request.url).searchParams.get("session_id") || "";
  if (!/^cs_(?:test|live)_[A-Za-z0-9]+$/.test(sessionId)) {
    return messagePage(400, "Checkout reference not recognised", "Use the checkout link from Stubhead and return with its session reference.");
  }

  let record = dbGetLicenceBySession(sessionId);
  for (let attempt = 0; !record && attempt < 40; attempt += 1) {
    await pause(250);
    record = dbGetLicenceBySession(sessionId);
  }
  if (record) {
    if (record.status !== "active") {
      return messagePage(403, "Licence revoked", "This licence is no longer active because the payment was refunded or the subscription ended.");
    }
    return licencePage(record, request);
  }

  if (Bun.env.STUBHEAD_STRIPE_CLI_FALLBACK === "1") {
    try {
      const purchase = await verifiedPurchase(sessionId);
      if (!purchase) {
        return messagePage(402, "Payment not verified", "No completed purchase for a supported Stubhead plan was found. Finish checkout, then return to this page.");
      }
      record = await createLicence(sessionId, purchase.email, purchase.tier);
      return licencePage(record, request);
    } catch {
      return messagePage(503, "We could not verify this checkout", "The payment verification service is unavailable right now. Try this page again in a moment; no key has been issued yet.");
    }
  }
  return messagePage(202, "Your licence is being prepared", "Stripe has returned your checkout. The signed key will appear here as soon as the payment webhook is verified; reload this page in a moment.");
}

function resend(request: Request, ip: string): Response {
  if (!rateAllowed(ip, "resend", 20)) {
    return messagePage(429, "Please wait a moment", "Too many resend requests came from this connection. Try again in a minute.");
  }
  const sessionId = new URL(request.url).searchParams.get("session_id") || "";
  if (!/^cs_(?:test|live)_[A-Za-z0-9]+$/.test(sessionId)) {
    return messagePage(400, "Checkout reference not recognised", "Open the resend link from your original Stubhead checkout.");
  }
  const record = dbGetLicenceBySession(sessionId);
  if (!record) {
    return messagePage(404, "No licence found for this checkout", "Complete the payment verification first. If you have paid, return to the original thanks link.");
  }
  if (record.status !== "active") {
    return messagePage(403, "Licence revoked", "This licence is no longer active because the payment was refunded or the subscription ended.");
  }
  return licencePage(record, request, "Your licence is here again");
}

// ── Site-Tier OIDC SSO & Licence Resend API ──────────────────────────────────

const SSO_STATE_TTL_SEC = 10 * 60;

function requestOrigin(request: Request): string {
  const url = new URL(request.url);
  const forwardedProto = (request.headers.get("x-forwarded-proto") || "").split(",")[0].trim().toLowerCase();
  const forwardedHost = (request.headers.get("x-forwarded-host") || "").split(",")[0].trim();
  if (forwardedHost && /^[A-Za-z0-9.:-]+$/.test(forwardedHost)) {
    const proto = forwardedProto === "https" || forwardedProto === "http" ? forwardedProto : url.protocol.replace(":", "");
    return `${proto}://${forwardedHost}`;
  }
  return url.origin;
}

function isLoopbackHost(hostname: string): boolean {
  const lower = hostname.toLowerCase();
  return lower === "localhost" || lower === "127.0.0.1" || lower === "::1" || lower === "[::1]";
}

function parseOidcUrl(raw: string): URL | null {
  try {
    const parsed = new URL(raw.trim());
    if (parsed.username || parsed.password) return null;
    if (parsed.protocol === "https:") return parsed;
    if (parsed.protocol === "http:" && isLoopbackHost(parsed.hostname)) return parsed;
    return null;
  } catch {
    return null;
  }
}

function normalizeDomain(raw: string): string | null {
  const cleaned = raw.trim().replace(/^@+/, "").toLowerCase();
  if (!cleaned || cleaned.length > 253) return null;
  if (!/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$/.test(cleaned)) return null;
  return cleaned;
}

function normalizeSlug(raw: string): string | null {
  const cleaned = raw.trim().toLowerCase();
  if (!/^[a-z0-9][a-z0-9._-]{1,62}$/.test(cleaned)) return null;
  return cleaned;
}

function deriveSlugFromDomain(domain: string, fallbackId: string): string {
  const candidate = domain
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  if (candidate.length >= 2) return candidate;
  return `org-${fallbackId.replace(/[^a-z0-9]/gi, "").toLowerCase().slice(0, 12) || "site"}`;
}

function formatMaskedSsoConfig(config: SsoConfigRecord) {
  return {
    configured: true,
    slug: config.slug,
    issuer: config.issuer,
    clientId: config.clientId,
    clientSecretConfigured: Boolean(config.clientSecret),
    clientSecret: "••••••••",
    allowedDomain: config.allowedDomain,
    enabled: config.enabled,
    loginUrl: `/api/sso/login?org=${encodeURIComponent(config.slug)}`,
    updatedAt: config.updatedAt,
  };
}

async function requireSiteParent(
  request: Request,
): Promise<{ ok: true; claims: VerifiedLicenceClaims; parentSessionId: string; parent: StoredLicence } | { ok: false; response: Response }> {
  const auth = await authenticateRequest(request, 401);
  if (!auth.ok) return { ok: false, response: json({ error: auth.error, code: auth.code }, auth.status) };
  const { claims } = auth;
  if (claims.isSeat) {
    return {
      ok: false,
      response: json({ error: "OIDC SSO can only be configured by the primary Site licence holder.", code: "SITE_REQUIRED" }, 403),
    };
  }
  if (claims.tier !== "site") {
    return {
      ok: false,
      response: json({ error: "OIDC SSO requires an active Site licence.", code: "SITE_REQUIRED" }, 403),
    };
  }
  const dbParent = (claims.order ? dbGetLicenceBySession(claims.order) : null) || dbGetLicenceByKey(claims.key);
  if (!dbParent || dbParent.status !== "active" || dbParent.tier !== "site") {
    return {
      ok: false,
      response: json({ error: "An active Site licence record is required to configure SSO.", code: "SITE_REQUIRED" }, 403),
    };
  }
  return { ok: true, claims, parentSessionId: dbParent.sessionId, parent: dbParent };
}

async function handleGetSsoConfig(request: Request): Promise<Response> {
  const site = await requireSiteParent(request);
  if (!site.ok) return site.response;

  const existing = dbGetSsoConfigByParent(db, site.parentSessionId);
  if (!existing) return json({ configured: false });
  return json(formatMaskedSsoConfig(existing));
}

async function handlePutSsoConfig(request: Request): Promise<Response> {
  const site = await requireSiteParent(request);
  if (!site.ok) return site.response;

  const parsedBody = await readJsonCapped(request, 32 * 1024);
  if (!parsedBody.ok) return parsedBody.response;
  const body = parsedBody.data;
  if (!isObject(body)) return json({ error: "Request body must be a JSON object." }, 400);

  if (typeof body.issuer !== "string" || !body.issuer.trim()) {
    return json({ error: "Provide a valid OIDC issuer URL." }, 400);
  }
  const parsedIssuer = parseOidcUrl(body.issuer);
  if (!parsedIssuer) {
    return json({ error: "OIDC issuer must be an https:// URL (or http://localhost for local testing)." }, 400);
  }
  const issuer = parsedIssuer.toString().replace(/\/+$/, "");

  if (typeof body.clientId !== "string" || !body.clientId.trim() || body.clientId.trim().length > 256) {
    return json({ error: "Provide a valid OIDC clientId." }, 400);
  }
  const clientId = body.clientId.trim();

  if (typeof body.allowedDomain !== "string") {
    return json({ error: "Provide a valid allowedDomain (e.g. company.com)." }, 400);
  }
  const allowedDomain = normalizeDomain(body.allowedDomain);
  if (!allowedDomain) {
    return json({ error: "Provide a valid allowedDomain (e.g. company.com)." }, 400);
  }

  let enabled = true;
  if (body.enabled !== undefined) {
    if (typeof body.enabled !== "boolean") return json({ error: "enabled must be a boolean." }, 400);
    enabled = body.enabled;
  }

  const existing = dbGetSsoConfigByParent(db, site.parentSessionId);

  let clientSecret = existing?.clientSecret || "";
  if (body.clientSecret !== undefined && body.clientSecret !== null) {
    if (typeof body.clientSecret !== "string" || body.clientSecret.length > 1024) {
      return json({ error: "clientSecret must be a string up to 1024 characters." }, 400);
    }
    if (body.clientSecret.trim()) {
      clientSecret = body.clientSecret.trim();
    }
  }
  if (!clientSecret) {
    return json({ error: "Provide a non-empty OIDC clientSecret." }, 400);
  }

  let slug: string;
  if (body.slug !== undefined && body.slug !== null && String(body.slug).trim() !== "") {
    if (typeof body.slug !== "string") return json({ error: "slug must be a string." }, 400);
    const normalized = normalizeSlug(body.slug);
    if (!normalized) {
      return json({ error: "slug must be 2–63 lowercase letters, digits, dots, underscores, or hyphens." }, 400);
    }
    const conflict = dbGetSsoConfigBySlug(db, normalized);
    if (conflict && conflict.parentSessionId !== site.parentSessionId) {
      return json({ error: "That organisation slug is already in use.", code: "SLUG_CONFLICT" }, 409);
    }
    slug = normalized;
  } else if (existing) {
    slug = existing.slug;
  } else {
    let candidate = deriveSlugFromDomain(allowedDomain, site.parentSessionId);
    const conflict = dbGetSsoConfigBySlug(db, candidate);
    if (conflict && conflict.parentSessionId !== site.parentSessionId) {
      candidate = `${candidate.slice(0, 48)}-${randomBytes(3).toString("hex")}`;
    }
    slug = candidate;
  }

  const nowSec = Math.floor(Date.now() / 1000);
  const record: SsoConfigRecord = {
    parentSessionId: site.parentSessionId,
    slug,
    issuer,
    clientId,
    clientSecret,
    allowedDomain,
    enabled,
    createdAt: existing?.createdAt ?? nowSec,
    updatedAt: nowSec,
  };
  dbUpsertSsoConfig(db, record);
  return json(formatMaskedSsoConfig(record));
}

type OidcDiscoveryDoc = {
  issuer?: string;
  authorization_endpoint: string;
  token_endpoint: string;
  jwks_uri?: string;
};

async function discoverOidc(issuer: string): Promise<OidcDiscoveryDoc> {
  const discoveryUrl = `${issuer.replace(/\/+$/, "")}/.well-known/openid-configuration`;
  const res = await fetch(discoveryUrl, {
    headers: { Accept: "application/json" },
    signal: AbortSignal.timeout(10_000),
  });
  if (!res.ok) throw new Error(`OIDC discovery failed with status ${res.status}`);
  const parsed: unknown = await res.json();
  if (
    !isObject(parsed) ||
    typeof parsed.authorization_endpoint !== "string" ||
    typeof parsed.token_endpoint !== "string"
  ) {
    throw new Error("OIDC discovery document is missing required endpoints.");
  }
  if (!parseOidcUrl(parsed.authorization_endpoint) || !parseOidcUrl(parsed.token_endpoint)) {
    throw new Error("OIDC discovery endpoints must use valid URLs.");
  }
  let jwksUri: string | undefined;
  if (typeof parsed.jwks_uri === "string" && parsed.jwks_uri.trim()) {
    if (!parseOidcUrl(parsed.jwks_uri)) throw new Error("OIDC discovery jwks_uri is invalid.");
    jwksUri = parsed.jwks_uri.trim();
  }
  return {
    issuer: typeof parsed.issuer === "string" ? parsed.issuer : undefined,
    authorization_endpoint: parsed.authorization_endpoint,
    token_endpoint: parsed.token_endpoint,
    jwks_uri: jwksUri,
  };
}

async function computePkceChallenge(codeVerifier: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(codeVerifier));
  return Buffer.from(digest).toString("base64url");
}

function decodeBase64UrlJson(segment: string): Record<string, unknown> | null {
  try {
    const parsed: unknown = JSON.parse(Buffer.from(segment, "base64url").toString("utf8"));
    return isObject(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

type IdTokenVerifyResult =
  | { ok: true; email: string; sub: string }
  | { ok: false; status: number; code: string; error: string };

async function verifyOidcIdToken(
  idToken: string,
  opts: {
    issuer: string;
    clientId: string;
    clientSecret: string;
    nonce: string;
    allowedDomain: string;
    jwksUri?: string;
  },
): Promise<IdTokenVerifyResult> {
  const parts = idToken.trim().split(".");
  if (parts.length !== 3 || parts.some((p) => !p)) {
    return { ok: false, status: 401, code: "INVALID_ID_TOKEN", error: "Malformed ID token." };
  }
  const [headerB64, payloadB64, sigB64] = parts;
  const header = decodeBase64UrlJson(headerB64);
  const payload = decodeBase64UrlJson(payloadB64);
  if (!header || !payload) {
    return { ok: false, status: 401, code: "INVALID_ID_TOKEN", error: "ID token header or payload could not be decoded." };
  }

  const alg = typeof header.alg === "string" ? header.alg : "";
  const signingInput = new TextEncoder().encode(`${headerB64}.${payloadB64}`);
  const signatureBytes = new Uint8Array(Buffer.from(sigB64, "base64url"));
  if (signatureBytes.byteLength === 0) {
    return { ok: false, status: 401, code: "INVALID_ID_TOKEN", error: "Missing ID token signature." };
  }

  let signatureValid = false;
  if (alg === "RS256") {
    if (!opts.jwksUri) {
      return { ok: false, status: 401, code: "INVALID_ID_TOKEN", error: "Identity provider did not advertise a jwks_uri for RS256." };
    }
    let jwksData: unknown;
    try {
      const jwksRes = await fetch(opts.jwksUri, {
        headers: { Accept: "application/json" },
        signal: AbortSignal.timeout(10_000),
      });
      if (!jwksRes.ok) throw new Error(`JWKS HTTP ${jwksRes.status}`);
      jwksData = await jwksRes.json();
    } catch {
      return { ok: false, status: 502, code: "JWKS_FETCH_FAILED", error: "Could not fetch identity provider JWKS keys." };
    }
    if (!isObject(jwksData) || !Array.isArray(jwksData.keys)) {
      return { ok: false, status: 401, code: "INVALID_ID_TOKEN", error: "Identity provider returned an invalid JWKS document." };
    }
    const kid = typeof header.kid === "string" && header.kid ? header.kid : null;
    const rawKeys: unknown[] = jwksData.keys;
    const candidates = rawKeys.filter((item): item is Record<string, unknown> => {
      if (!isObject(item)) return false;
      if (item.kty !== "RSA" || typeof item.n !== "string" || typeof item.e !== "string") return false;
      if (typeof item.use === "string" && item.use !== "sig") return false;
      if (kid && item.kid !== kid) return false;
      return true;
    });
    for (const jwk of candidates) {
      try {
        const key = await crypto.subtle.importKey(
          "jwk",
          { kty: "RSA", n: jwk.n as string, e: jwk.e as string, alg: "RS256", ext: true },
          { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
          false,
          ["verify"],
        );
        if (await crypto.subtle.verify("RSASSA-PKCS1-v1_5", key, signatureBytes, signingInput)) {
          signatureValid = true;
          break;
        }
      } catch {
        continue;
      }
    }
  } else if (alg === "HS256") {
    if (!opts.clientSecret) {
      return { ok: false, status: 401, code: "INVALID_ID_TOKEN", error: "HS256 verification requires a configured clientSecret." };
    }
    try {
      const hmacKey = await crypto.subtle.importKey(
        "raw",
        new TextEncoder().encode(opts.clientSecret),
        { name: "HMAC", hash: "SHA-256" },
        false,
        ["verify"],
      );
      signatureValid = await crypto.subtle.verify("HMAC", hmacKey, signatureBytes, signingInput);
    } catch {
      signatureValid = false;
    }
  } else {
    return { ok: false, status: 401, code: "UNSUPPORTED_ID_TOKEN_ALG", error: `Unsupported ID token algorithm: ${alg || "none"}.` };
  }

  if (!signatureValid) {
    return { ok: false, status: 401, code: "INVALID_ID_TOKEN_SIGNATURE", error: "ID token signature verification failed." };
  }

  const expectedIssuer = opts.issuer.replace(/\/+$/, "");
  const tokenIssuer = typeof payload.iss === "string" ? payload.iss.replace(/\/+$/, "") : "";
  if (tokenIssuer !== expectedIssuer) {
    return { ok: false, status: 401, code: "INVALID_ISSUER", error: "ID token issuer does not match configured OIDC issuer." };
  }

  const aud = payload.aud;
  let audValid = false;
  if (typeof aud === "string") {
    audValid = aud === opts.clientId;
  } else if (Array.isArray(aud)) {
    audValid = aud.includes(opts.clientId) && (aud.length === 1 || payload.azp === opts.clientId);
  }
  if (!audValid) {
    return { ok: false, status: 401, code: "INVALID_AUDIENCE", error: "ID token audience does not match configured clientId." };
  }

  const nowSec = Math.floor(Date.now() / 1000);
  if (typeof payload.exp !== "number" || !Number.isFinite(payload.exp) || payload.exp <= nowSec) {
    return { ok: false, status: 401, code: "ID_TOKEN_EXPIRED", error: "ID token has expired." };
  }
  if (payload.nbf !== undefined && (typeof payload.nbf !== "number" || payload.nbf > nowSec + 60)) {
    return { ok: false, status: 401, code: "ID_TOKEN_NOT_YET_VALID", error: "ID token is not valid yet." };
  }
  if (typeof payload.nonce !== "string" || payload.nonce !== opts.nonce) {
    return { ok: false, status: 401, code: "INVALID_NONCE", error: "ID token nonce mismatch." };
  }
  if (payload.email_verified === false) {
    return { ok: false, status: 403, code: "EMAIL_UNVERIFIED", error: "SSO account email is not verified." };
  }
  if (!isValidEmail(payload.email)) {
    return { ok: false, status: 403, code: "MISSING_EMAIL", error: "ID token did not include a valid email claim." };
  }
  const email = payload.email.trim().toLowerCase();
  const emailDomain = email.slice(email.lastIndexOf("@") + 1).toLowerCase();
  if (emailDomain !== opts.allowedDomain.toLowerCase()) {
    return {
      ok: false,
      status: 403,
      code: "DOMAIN_NOT_ALLOWED",
      error: `Email domain "${emailDomain}" is not permitted for this organisation.`,
    };
  }
  const sub = typeof payload.sub === "string" && payload.sub ? payload.sub : email;
  return { ok: true, email, sub };
}

async function handleSsoLogin(request: Request, ip: string): Promise<Response> {
  if (!rateAllowed(ip, "sso_login", 30)) {
    return json({ error: "Too many SSO login attempts. Try again in a minute." }, 429);
  }
  const org = (new URL(request.url).searchParams.get("org") || "").trim();
  if (!org) return json({ error: "An org query parameter is required." }, 400);

  const config = dbGetSsoConfigByOrg(db, org);
  if (!config) return json({ error: "No SSO configuration found for that organisation." }, 404);
  if (!config.enabled) return json({ error: "SSO is disabled for this organisation.", code: "SSO_DISABLED" }, 403);

  const parent = dbGetLicenceBySession(config.parentSessionId);
  if (!parent || parent.status !== "active" || parent.tier !== "site") {
    return json({ error: "The Site licence for this organisation is not active.", code: "LICENCE_REVOKED" }, 403);
  }

  let discovery: OidcDiscoveryDoc;
  try {
    discovery = await discoverOidc(config.issuer);
  } catch {
    return json({ error: "Could not reach the configured OIDC identity provider.", code: "DISCOVERY_FAILED" }, 502);
  }

  const state = randomBytes(32).toString("base64url");
  const nonce = randomBytes(32).toString("base64url");
  const codeVerifier = randomBytes(32).toString("base64url");
  const codeChallenge = await computePkceChallenge(codeVerifier);
  const redirectUri = `${requestOrigin(request)}/api/sso/callback`;
  const nowSec = Math.floor(Date.now() / 1000);

  dbInsertSsoState(db, {
    state,
    parentSessionId: config.parentSessionId,
    nonce,
    codeVerifier,
    redirectUri,
    expiresAt: nowSec + SSO_STATE_TTL_SEC,
    usedAt: null,
    createdAt: nowSec,
  });

  const authUrl = new URL(discovery.authorization_endpoint);
  authUrl.searchParams.set("response_type", "code");
  authUrl.searchParams.set("client_id", config.clientId);
  authUrl.searchParams.set("redirect_uri", redirectUri);
  authUrl.searchParams.set("scope", "openid email profile");
  authUrl.searchParams.set("state", state);
  authUrl.searchParams.set("nonce", nonce);
  authUrl.searchParams.set("code_challenge", codeChallenge);
  authUrl.searchParams.set("code_challenge_method", "S256");

  return new Response(null, {
    status: 302,
    headers: {
      Location: authUrl.toString(),
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
    },
  });
}

async function handleSsoCallback(request: Request, ip: string): Promise<Response> {
  if (!rateAllowed(ip, "sso_callback", 60)) {
    return json({ error: "Too many SSO callback requests. Try again in a minute." }, 429);
  }
  const params = new URL(request.url).searchParams;
  const idpError = params.get("error");
  if (idpError) {
    return json({ error: `Identity provider rejected login (${idpError}).`, code: "IDP_ERROR" }, 400);
  }
  const code = (params.get("code") || "").trim();
  const state = (params.get("state") || "").trim();
  if (!code || !state) {
    return json({ error: "Missing OIDC code or state parameter.", code: "INVALID_SSO_CALLBACK" }, 400);
  }

  const nowSec = Math.floor(Date.now() / 1000);
  const stateRow = dbConsumeSsoState(db, state, nowSec);
  if (!stateRow) {
    return json({ error: "Invalid, expired, or already-used SSO state.", code: "INVALID_SSO_STATE" }, 400);
  }

  const config = dbGetSsoConfigByParent(db, stateRow.parentSessionId);
  if (!config || !config.enabled) {
    return json({ error: "SSO is not enabled for this organisation.", code: "SSO_DISABLED" }, 403);
  }

  const parent = dbGetLicenceBySession(stateRow.parentSessionId);
  if (!parent || parent.status !== "active" || parent.tier !== "site") {
    return json({ error: "The Site licence for this organisation is not active.", code: "LICENCE_REVOKED" }, 403);
  }

  let discovery: OidcDiscoveryDoc;
  try {
    discovery = await discoverOidc(config.issuer);
  } catch {
    return json({ error: "Could not reach the configured OIDC identity provider.", code: "DISCOVERY_FAILED" }, 502);
  }

  let tokenPayload: unknown;
  try {
    const formBody = new URLSearchParams({
      grant_type: "authorization_code",
      code,
      redirect_uri: stateRow.redirectUri,
      client_id: config.clientId,
      client_secret: config.clientSecret,
      code_verifier: stateRow.codeVerifier,
    });
    const tokenRes = await fetch(discovery.token_endpoint, {
      method: "POST",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded",
        Accept: "application/json",
      },
      body: formBody.toString(),
      signal: AbortSignal.timeout(10_000),
    });
    if (!tokenRes.ok) {
      return json({ error: "Token exchange with identity provider failed.", code: "TOKEN_EXCHANGE_FAILED" }, 401);
    }
    tokenPayload = await tokenRes.json();
  } catch {
    return json({ error: "Could not complete OIDC token exchange.", code: "TOKEN_EXCHANGE_FAILED" }, 502);
  }

  if (!isObject(tokenPayload) || typeof tokenPayload.id_token !== "string" || !tokenPayload.id_token.trim()) {
    return json({ error: "Identity provider did not return an id_token.", code: "MISSING_ID_TOKEN" }, 401);
  }

  const verified = await verifyOidcIdToken(tokenPayload.id_token, {
    issuer: config.issuer,
    clientId: config.clientId,
    clientSecret: config.clientSecret,
    nonce: stateRow.nonce,
    allowedDomain: config.allowedDomain,
    jwksUri: discovery.jwks_uri,
  });
  if (!verified.ok) {
    return json({ error: verified.error, code: verified.code }, verified.status);
  }

  // Reuse existing active Site seat for this email, or mint a new unlimited internal seat key.
  let seatKey: string;
  let seatExpiresAt: number;
  const existingSeat = dbFindActiveSeatByEmail(db, parent.sessionId, verified.email, nowSec + 3600);
  if (existingSeat) {
    seatKey = existingSeat.key;
    seatExpiresAt = existingSeat.expiresAt;
  } else {
    const seatId = randomUUID();
    const seatPayload: LicencePayload = {
      email: verified.email,
      exp: parent.expiresAt,
      iat: nowSec,
      order: `seat:${parent.sessionId}:${seatId}`,
      product: "stubhead",
      seats: 1,
      tier: "site",
      v: 1,
    };
    try {
      seatKey = await signAndVerifyLicence(seatPayload);
    } catch {
      return json({ error: "Could not issue an internal Site seat key right now." }, 500);
    }
    seatExpiresAt = parent.expiresAt;
    dbInsertTeamSeat({
      id: seatId,
      parentSessionId: parent.sessionId,
      seatEmail: verified.email,
      key: seatKey,
      expiresAt: seatExpiresAt,
      status: "active",
      createdAt: nowSec,
      revokedAt: null,
    });
  }

  return new Response(null, {
    status: 302,
    headers: {
      Location: "/",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
      "Set-Cookie": buildLicenceCookie(seatKey, seatExpiresAt, request),
    },
  });
}

async function handleApiLicenceResend(request: Request, ip: string): Promise<Response> {
  if (!rateAllowed(ip, "api_licence_resend", 10)) {
    return json({ error: "Too many licence resend requests. Try again in a minute." }, 429);
  }

  let targetEmail = "";
  let targetTier: Tier = "pro";
  let targetKey = "";
  let targetExpiresAt = 0;
  let targetSessionId: string | undefined;

  const authKey = extractLicenceKey(request);
  if (authKey) {
    const auth = await authenticateRequest(request, 401);
    if (!auth.ok) return json({ error: auth.error, code: auth.code }, auth.status);
    targetEmail = auth.claims.email;
    targetTier = auth.claims.tier;
    targetKey = auth.claims.key;
    targetExpiresAt = auth.claims.expiresAt;
    if (!auth.claims.isSeat && auth.claims.order) targetSessionId = auth.claims.order;
  } else {
    const parsedBody = await readJsonCapped(request, 16 * 1024);
    if (!parsedBody.ok) return parsedBody.response;
    const body = parsedBody.data;
    if (!isObject(body) || typeof body.sessionId !== "string" || !/^cs_(?:test|live)_[A-Za-z0-9]+$/.test(body.sessionId.trim())) {
      return json({ error: "Provide an active licence key or a valid checkout sessionId." }, 400);
    }
    const sessionId = body.sessionId.trim();
    const record = dbGetLicenceBySession(sessionId);
    if (!record) return json({ error: "No licence found for that checkout session." }, 404);
    if (record.status !== "active") {
      return json({ error: "This licence has been revoked.", code: "LICENCE_REVOKED" }, 403);
    }
    if (body.email !== undefined && body.email !== null && String(body.email).trim() !== "") {
      if (typeof body.email !== "string" || body.email.trim().toLowerCase() !== record.email.toLowerCase()) {
        return json({ error: "Email address does not match that checkout session." }, 403);
      }
    }
    targetEmail = record.email;
    targetTier = record.tier;
    targetKey = record.key;
    targetExpiresAt = record.expiresAt;
    targetSessionId = record.sessionId;
  }

  if (!rateAllowed(`email:${targetEmail.toLowerCase()}`, "api_licence_resend_target", 5)) {
    return json({ error: "Too many resend emails for this address. Try again in a minute." }, 429);
  }

  if (!isEmailConfigured()) {
    return json(
      { error: "Email delivery is not configured on this deployment yet.", code: "EMAIL_UNCONFIGURED" },
      503,
    );
  }

  try {
    const result = await sendLicenceEmail({
      to: targetEmail,
      tier: targetTier,
      tierName: plans[targetTier].name,
      tierPrice: plans[targetTier].price,
      licenceKey: targetKey,
      expiresAt: targetExpiresAt,
      sessionId: targetSessionId,
      reason: "resend",
      publicOrigin: Bun.env.STUBHEAD_PUBLIC_ORIGIN || requestOrigin(request),
    });
    return json({ sent: result.sent, to: targetEmail, transport: result.transport });
  } catch {
    return json({ error: "Could not dispatch the licence email right now." }, 502);
  }
}

// ── Legal Pages (ALGD LTD) ───────────────────────────────────────────────────

function legalPage(title: string, eyebrow: string, paragraphs: string[]): Response {
  const body = paragraphs.map((p) => `<p class="licence-intro">${p}</p>`).join("\n");
  const html = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="#f5f2e9"><title>${htmlEscape(title)} — Stubhead</title><link rel="stylesheet" href="/styles.css"></head>
<body class="licence-page"><div class="page-shell"><header class="masthead thanks-masthead"><a class="brand" href="/" aria-label="Stubhead home"><span class="brand-stamp" aria-hidden="true">S<span>/</span></span><span class="brand-name">stubhead</span></a><p class="eyebrow">${htmlEscape(eyebrow)}</p></header><main class="licence-main"><p class="eyebrow"><span class="eyebrow-mark" aria-hidden="true"></span> LEGAL / ALGD LTD</p><h1>${htmlEscape(title)}.</h1>${body}<p class="licence-note"><a href="/compare">Compare</a> · <a href="/migrate">Migrate</a> · <a href="/download">Download</a> · <a href="/support">Support</a> · <a href="/terms">Terms</a> · <a href="/privacy">Privacy</a> · <a href="/refunds">Refunds</a> · <a href="${BILLING_PORTAL_URL}" rel="noopener">Billing portal</a></p><a class="back-link" href="/">← Return to the workbench</a></main></div></body></html>`;
  return new Response(html, {
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "public, max-age=300",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
    },
  });
}

function termsPage(): Response {
  return legalPage("Terms of Service", "LEGAL / TERMS", [
    `Stubhead is provided by ALGD LTD, 121 Glencam Road, Omagh, Tyrone, BT79 7HB, United Kingdom (company number NI744090), contact <a href="mailto:${SUPPORT_EMAIL}">${SUPPORT_EMAIL}</a>. Stubhead costs £390 per seat per year (Pro), £1,500 per year for 5 seats (Team), or £4,900 per year (Site), flat, billed annually in advance through Stripe.`,
    "You own the records you create and may export them at any time; we process them to run the service. The service is provided on a best-efforts basis and is not a substitute for the customer's own professional judgement or regulatory obligations. To the extent the law allows, our total liability is limited to the fees paid in the 12 months before the claim, and we exclude liability for consequential loss.",
    `You may cancel at any time; access continues to the end of the paid period and export stays available for 30 days after that. Governed by the laws of Northern Ireland. Last updated 2026-09-28.`,
  ]);
}

function privacyPage(): Response {
  return legalPage("Privacy Policy", "LEGAL / PRIVACY", [
    `Controller: ALGD LTD, 121 Glencam Road, Omagh, Tyrone, BT79 7HB, United Kingdom (company number NI744090). Data-protection contact: <a href="mailto:${SUPPORT_EMAIL}">${SUPPORT_EMAIL}</a>.`,
    "We hold account details, the operational records the customer's team enters (including uploaded survey files, saved syntax projects, and batch outputs while active), and billing identifiers from Stripe — never card data. The customer is the controller of the records it enters; we are the processor.",
    `Data lives on servers provided by Fly.io (UK London) with the database and uploaded files on an encrypted-at-rest volume; payments are handled by Stripe, Inc. One session cookie; no analytics cookies, no advertising trackers. Visits to the public pages are counted with Cloudflare Web Analytics, a cookieless page counter run by Cloudflare, Inc.: it receives the page address, referrer, browser type and load timings, never your files, syntax or results, and it is the only third-party script on the site. Records are kept while the account is open and deleted within 30 days of cancellation on request; backups age out within 7 days. Export, correction and deletion requests go to <a href="mailto:${SUPPORT_EMAIL}">${SUPPORT_EMAIL}</a>. Last updated 2026-12-23.`,
  ]);
}

function refundsPage(): Response {
  return legalPage("Refund Policy", "LEGAL / REFUNDS", [
    `Stubhead is provided by ALGD LTD, 121 Glencam Road, Omagh, Tyrone, BT79 7HB, United Kingdom (company number NI744090). Cancel any time from the <a href="${BILLING_PORTAL_URL}" rel="noopener">billing portal</a> or by writing to <a href="mailto:${SUPPORT_EMAIL}">${SUPPORT_EMAIL}</a>.`,
    "We refund the current billing period in full if you cancel within 14 days of a charge, and pro-rata for any month where the service was unavailable for more than 48 hours due to our fault. Failed payments are retried for 7 days with notice; after that the account becomes read-only until payment succeeds. Last updated 2026-09-28.",
  ]);
}

// ── Health (Lookout) ─────────────────────────────────────────────────────────

const STARTED_AT = Date.now();

// Readiness for uptime monitoring. Reports booleans only — never ids, paths or secret values.
async function healthz(request: Request): Promise<Response> {
  let dbOk = false;
  try {
    dbOk = db.query("SELECT 1 AS ok").get() !== null;
  } catch {
    dbOk = false;
  }
  const engine = await Bun.file(STUBHEAD).exists();
  const webhookSecret = Boolean(Bun.env.STUBHEAD_STRIPE_WEBHOOK_SECRET?.trim());
  const signingPath = Bun.env.STUBHEAD_SIGNING_KEY_PATH || join(homedir(), ".config", "stubhead", "licence-signing.pem");
  const signing = Boolean(Bun.env.STUBHEAD_SIGNING_KEY_PEM?.trim()) || (await Bun.file(signingPath).exists());
  const email = isEmailConfigured();
  const ok = dbOk && engine && webhookSecret && signing;
  const body = {
    ok,
    live: stripeLiveMode,
    db: dbOk,
    engine,
    webhookSecret,
    signing,
    email,
    uptimeSec: Math.floor((Date.now() - STARTED_AT) / 1000),
  };
  return new Response(request.method === "HEAD" ? null : JSON.stringify(body), {
    status: ok ? 200 : 503,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
    },
  });
}

// ── Static Assets & Router ───────────────────────────────────────────────────

const mimeTypes: Record<string, string> = {
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".ts": "text/javascript; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
  ".txt": "text/plain; charset=utf-8",
  ".xml": "application/xml; charset=utf-8",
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

async function serveStaticHtml(filename: string): Promise<Response> {
  const filePath = resolve(PUBLIC_DIR, filename);
  if (!filePath.startsWith(`${PUBLIC_DIR}${sep}`)) return new Response("Not found", { status: 404 });
  const file = Bun.file(filePath);
  if (!(await file.exists())) return new Response("Not found", { status: 404 });
  return new Response(file, {
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "public, max-age=300",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
    },
  });
}

function matchPathParam(pathname: string, prefix: string): string | null {
  if (!pathname.startsWith(prefix)) return null;
  const raw = pathname.slice(prefix.length);
  if (!raw || raw.includes("/")) return null;
  try {
    const decoded = decodeURIComponent(raw);
    return decoded && !decoded.includes("/") ? decoded : null;
  } catch {
    return null;
  }
}

async function handle(request: Request, ip: string): Promise<Response> {
  const url = new URL(request.url);
  const { pathname } = url;

  if ((pathname === "/healthz" || pathname === "/api/health") && (request.method === "GET" || request.method === "HEAD")) {
    return healthz(request);
  }
  if (pathname === "/checkout" && request.method === "GET") return checkoutRedirect(request, ip);
  if (pathname === "/thanks" && request.method === "GET") return thanks(request, ip);
  if (pathname === "/resend" && request.method === "GET") return resend(request, ip);
  if ((pathname === "/open-sav-file" || pathname === "/open-sav-file/") && (request.method === "GET" || request.method === "HEAD")) {
    return serveStaticHtml("open-sav-file.html");
  }
  if ((pathname === "/run-spss-syntax-online" || pathname === "/run-spss-syntax-online/") && (request.method === "GET" || request.method === "HEAD")) {
    return serveStaticHtml("run-spss-syntax-online.html");
  }
  if ((pathname === "/compare" || pathname === "/compare/") && (request.method === "GET" || request.method === "HEAD")) {
    return serveStaticHtml("compare.html");
  }
  if ((pathname === "/migrate" || pathname === "/migrate/") && (request.method === "GET" || request.method === "HEAD")) {
    return serveStaticHtml("migrate.html");
  }
  if ((pathname === "/download" || pathname === "/download/") && (request.method === "GET" || request.method === "HEAD")) {
    return serveStaticHtml("download.html");
  }
  if ((pathname === "/support" || pathname === "/support/") && (request.method === "GET" || request.method === "HEAD")) {
    return serveStaticHtml("support.html");
  }
  if ((pathname === "/terms" || pathname === "/terms/") && (request.method === "GET" || request.method === "HEAD")) return termsPage();
  if ((pathname === "/privacy" || pathname === "/privacy/") && (request.method === "GET" || request.method === "HEAD")) return privacyPage();
  if ((pathname === "/refunds" || pathname === "/refunds/") && (request.method === "GET" || request.method === "HEAD")) return refundsPage();

  if (pathname === "/api/inspect" && request.method === "POST") {
    if (!rateAllowed(ip, "inspect", 20)) return json({ error: "Too many file inspections. Try again in a minute." }, 429);
    return inspectUpload(request);
  }
  if (pathname === "/api/run" && request.method === "POST") {
    if (!rateAllowed(ip, "run", 60)) return json({ error: "Too many runs. Try again in a minute." }, 429);
    return runSyntax(request);
  }
  if (pathname === "/api/export" && request.method === "POST") {
    if (!rateAllowed(ip, "export", 30)) return json({ error: "Too many export requests. Try again in a minute." }, 429);
    return exportRun(request);
  }
  if (pathname === "/api/demo" && request.method === "GET") {
    if (!rateAllowed(ip, "demo", 30)) return json({ error: "Too many demo loads. Try again in a minute." }, 429);
    return loadDemo();
  }
  if (pathname === "/api/stripe-webhook" && request.method === "POST") return stripeWebhook(request);

  // Account / licence auth
  if (pathname === "/api/me" && request.method === "GET") return handleMe(request);
  if (pathname === "/api/activate" && request.method === "POST") {
    if (!rateAllowed(ip, "activate", 30)) return json({ error: "Too many activation attempts. Try again in a minute." }, 429);
    return handleActivate(request);
  }
  if (pathname === "/api/logout" && request.method === "POST") return handleLogout(request);
  if (pathname === "/api/licence/resend" && request.method === "POST") return handleApiLicenceResend(request, ip);

  // Site-tier OIDC SSO
  if (pathname === "/api/sso/config" && request.method === "GET") return handleGetSsoConfig(request);
  if (pathname === "/api/sso/config" && request.method === "PUT") {
    if (!rateAllowed(ip, "sso_config", 30)) return json({ error: "Too many SSO configuration requests. Try again in a minute." }, 429);
    return handlePutSsoConfig(request);
  }
  if (pathname === "/api/sso/login" && request.method === "GET") return handleSsoLogin(request, ip);
  if (pathname === "/api/sso/callback" && request.method === "GET") return handleSsoCallback(request, ip);

  // Team seats
  if (pathname === "/api/team/seats" && request.method === "GET") return listTeamSeats(request);
  if (pathname === "/api/team/seats" && request.method === "POST") {
    if (!rateAllowed(ip, "team_seats", 60)) return json({ error: "Too many seat requests. Try again in a minute." }, 429);
    return createTeamSeat(request);
  }
  const seatId = matchPathParam(pathname, "/api/team/seats/");
  if (seatId && request.method === "DELETE") return deleteTeamSeat(request, seatId);

  // Saved projects
  if (pathname === "/api/projects" && request.method === "GET") return listProjects(request);
  if (pathname === "/api/projects" && request.method === "POST") {
    if (!rateAllowed(ip, "projects", 60)) return json({ error: "Too many project requests. Try again in a minute." }, 429);
    return createProject(request);
  }
  const projectId = matchPathParam(pathname, "/api/projects/");
  if (projectId) {
    if (request.method === "GET") return getProject(request, projectId);
    if (request.method === "PUT") return updateProject(request, projectId);
    if (request.method === "DELETE") return deleteProject(request, projectId);
  }

  // Batch execution
  if (pathname === "/api/batch" && request.method === "GET") return listBatchJobs(request);
  if (pathname === "/api/batch" && request.method === "POST") {
    if (!rateAllowed(ip, "batch", 30)) return json({ error: "Too many batch requests. Try again in a minute." }, 429);
    return createBatchJob(request);
  }
  const batchId = matchPathParam(pathname, "/api/batch/");
  if (batchId && request.method === "GET") return getBatchJob(request, batchId);

  if (pathname.startsWith("/api/")) return json({ error: "API route not found." }, 404);
  if (request.method !== "GET" && request.method !== "HEAD") return new Response("Method not allowed", { status: 405 });
  return serveStatic(request);
}

// ── Startup ──────────────────────────────────────────────────────────────────

validatePlanConfiguration();
await initDatabase();

setInterval(() => {
  const now = Date.now();
  for (const [id, record] of datasets) {
    if (record.expiresAt <= now) void removeDataset(id);
  }
  for (const [key, bucket] of rateBuckets) {
    if (now - bucket.startedAt >= RATE_WINDOW_MS) rateBuckets.delete(key);
  }
  dbPruneExpiredSsoStates(db, Math.floor(now / 1000));
}, 60_000).unref();

const port = Number.parseInt(Bun.env.PORT || "3000", 10);
if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error("PORT must be between 1 and 65535.");
const server = Bun.serve({
  hostname: "0.0.0.0",
  port,
  async fetch(request, instance) {
    const flyClientIp = request.headers.get("fly-client-ip")?.trim();
    const forwardedIp = request.headers.get("x-forwarded-for")?.split(",")[0]?.trim();
    const ip = flyClientIp || forwardedIp || instance.requestIP(request)?.address || "unknown";
    const response = await handle(request, ip);
    const proto = (request.headers.get("x-forwarded-proto") || "").split(",")[0].trim().toLowerCase();
    if (proto === "https" || new URL(request.url).protocol === "https:") {
      const headers = new Headers(response.headers);
      headers.set("Strict-Transport-Security", "max-age=31536000");
      return new Response(response.body, { status: response.status, statusText: response.statusText, headers });
    }
    return response;
  },
});
console.log(`Stubhead workbench listening on http://0.0.0.0:${server.port} (Stripe mode: ${stripeLiveMode ? "live" : "test"})`);
