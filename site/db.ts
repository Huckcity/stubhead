import type { Database } from "bun:sqlite";

export type SsoConfigRecord = {
  parentSessionId: string;
  slug: string;
  issuer: string;
  clientId: string;
  clientSecret: string;
  allowedDomain: string;
  enabled: boolean;
  createdAt: number;
  updatedAt: number;
};

export type SsoStateRecord = {
  state: string;
  parentSessionId: string;
  nonce: string;
  codeVerifier: string;
  redirectUri: string;
  expiresAt: number;
  usedAt: number | null;
  createdAt: number;
};

type SsoConfigRow = {
  parent_session_id: string;
  slug: string;
  issuer: string;
  client_id: string;
  client_secret: string;
  allowed_domain: string;
  enabled: number;
  created_at: number;
  updated_at: number;
};

type SsoStateRow = {
  state: string;
  parent_session_id: string;
  nonce: string;
  code_verifier: string;
  redirect_uri: string;
  expires_at: number;
  used_at: number | null;
  created_at: number;
};

export type ActiveSeatLookup = {
  id: string;
  parentSessionId: string;
  seatEmail: string;
  key: string;
  expiresAt: number;
  status: string;
  createdAt: number;
  revokedAt: number | null;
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

function mapSsoConfigRow(row: SsoConfigRow): SsoConfigRecord {
  return {
    parentSessionId: row.parent_session_id,
    slug: row.slug,
    issuer: row.issuer,
    clientId: row.client_id,
    clientSecret: row.client_secret,
    allowedDomain: row.allowed_domain,
    enabled: row.enabled === 1,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
  };
}

function mapSsoStateRow(row: SsoStateRow): SsoStateRecord {
  return {
    state: row.state,
    parentSessionId: row.parent_session_id,
    nonce: row.nonce,
    codeVerifier: row.code_verifier,
    redirectUri: row.redirect_uri,
    expiresAt: row.expires_at,
    usedAt: row.used_at,
    createdAt: row.created_at,
  };
}

export function initSsoTables(db: Database): void {
  db.exec(`
    CREATE TABLE IF NOT EXISTS sso_configs (
      parent_session_id TEXT PRIMARY KEY,
      slug TEXT NOT NULL UNIQUE,
      issuer TEXT NOT NULL,
      client_id TEXT NOT NULL,
      client_secret TEXT NOT NULL,
      allowed_domain TEXT NOT NULL,
      enabled INTEGER NOT NULL DEFAULT 1,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_sso_configs_slug ON sso_configs(slug);

    CREATE TABLE IF NOT EXISTS sso_states (
      state TEXT PRIMARY KEY,
      parent_session_id TEXT NOT NULL,
      nonce TEXT NOT NULL,
      code_verifier TEXT NOT NULL,
      redirect_uri TEXT NOT NULL,
      expires_at INTEGER NOT NULL,
      used_at INTEGER,
      created_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_sso_states_expires ON sso_states(expires_at);
  `);
}

export function dbGetSsoConfigByParent(db: Database, parentSessionId: string): SsoConfigRecord | null {
  const row = db
    .query<SsoConfigRow, [string]>("SELECT * FROM sso_configs WHERE parent_session_id = ?")
    .get(parentSessionId);
  return row ? mapSsoConfigRow(row) : null;
}

export function dbGetSsoConfigByOrg(db: Database, org: string): SsoConfigRecord | null {
  const normalized = org.trim().toLowerCase();
  if (!normalized) return null;
  const row = db
    .query<SsoConfigRow, [string, string, string]>(
      `SELECT * FROM sso_configs
       WHERE lower(slug) = ? OR parent_session_id = ? OR lower(allowed_domain) = ?
       LIMIT 1`,
    )
    .get(normalized, org.trim(), normalized);
  return row ? mapSsoConfigRow(row) : null;
}

export function dbGetSsoConfigBySlug(db: Database, slug: string): SsoConfigRecord | null {
  const row = db
    .query<SsoConfigRow, [string]>("SELECT * FROM sso_configs WHERE lower(slug) = lower(?)")
    .get(slug);
  return row ? mapSsoConfigRow(row) : null;
}

export function dbUpsertSsoConfig(db: Database, config: SsoConfigRecord): void {
  db.prepare(`
    INSERT INTO sso_configs (
      parent_session_id, slug, issuer, client_id, client_secret,
      allowed_domain, enabled, created_at, updated_at
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(parent_session_id) DO UPDATE SET
      slug = excluded.slug,
      issuer = excluded.issuer,
      client_id = excluded.client_id,
      client_secret = excluded.client_secret,
      allowed_domain = excluded.allowed_domain,
      enabled = excluded.enabled,
      updated_at = excluded.updated_at
  `).run(
    config.parentSessionId,
    config.slug,
    config.issuer,
    config.clientId,
    config.clientSecret,
    config.allowedDomain,
    config.enabled ? 1 : 0,
    config.createdAt,
    config.updatedAt,
  );
}

export function dbInsertSsoState(db: Database, record: SsoStateRecord): void {
  db.prepare(`
    INSERT INTO sso_states (
      state, parent_session_id, nonce, code_verifier, redirect_uri,
      expires_at, used_at, created_at
    ) VALUES (?, ?, ?, ?, ?, ?, NULL, ?)
  `).run(
    record.state,
    record.parentSessionId,
    record.nonce,
    record.codeVerifier,
    record.redirectUri,
    record.expiresAt,
    record.createdAt,
  );
}

export function dbConsumeSsoState(db: Database, state: string, nowSec: number): SsoStateRecord | null {
  const tx = db.transaction((): SsoStateRecord | null => {
    const res = db
      .prepare(
        `UPDATE sso_states
         SET used_at = ?
         WHERE state = ? AND used_at IS NULL AND expires_at > ?`,
      )
      .run(nowSec, state, nowSec);
    if (res.changes !== 1) return null;
    const row = db.query<SsoStateRow, [string]>("SELECT * FROM sso_states WHERE state = ?").get(state);
    return row ? mapSsoStateRow(row) : null;
  });
  return tx();
}

export function dbPruneExpiredSsoStates(db: Database, nowSec: number): void {
  db.prepare("DELETE FROM sso_states WHERE expires_at <= ? OR (used_at IS NOT NULL AND used_at <= ?)").run(
    nowSec - 3600,
    nowSec - 3600,
  );
}

export function dbFindActiveSeatByEmail(
  db: Database,
  parentSessionId: string,
  email: string,
  minExpirySec: number,
): ActiveSeatLookup | null {
  const row = db
    .query<TeamSeatRow, [string, string, number]>(
      `SELECT * FROM team_seats
       WHERE parent_session_id = ?
         AND lower(seat_email) = lower(?)
         AND status = 'active'
         AND (expires_at = 0 OR expires_at > ?)
       ORDER BY created_at DESC
       LIMIT 1`,
    )
    .get(parentSessionId, email, minExpirySec);
  if (!row) return null;
  return {
    id: row.id,
    parentSessionId: row.parent_session_id,
    seatEmail: row.seat_email,
    key: row.key,
    expiresAt: row.expires_at,
    status: row.status,
    createdAt: row.created_at,
    revokedAt: row.revoked_at,
  };
}
