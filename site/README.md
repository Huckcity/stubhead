# Stubhead workbench

Run the local app from the repository root:

```sh
cd site && bun server.ts
```

For a local Stripe sandbox checkout, enable the authenticated CLI fallback:

```sh
cd site && STUBHEAD_STRIPE_CLI_FALLBACK=1 bun server.ts
```

The Bun server binds to `0.0.0.0` on port `3000` by default; set `PORT` for another port. Set `STUBHEAD_BIN` to override the `stubhead` CLI path (defaults to `../target/release/stubhead`).

## Health & search

- **`GET /healthz`** (alias `/api/health`): JSON readiness for Lookout — `ok`, `live`, `db`, `engine`, `webhookSecret`, `signing`, `email`, `uptimeSec`. Booleans only, `Cache-Control: no-store`; `200` when DB, engine binary, webhook secret and signing key are all ready, else `503`. Tests: `cd site && bun test`.
- **`/robots.txt`, `/sitemap.xml`, `/og.png`, `/favicon.svg`** are static files in `site/public/`; every public page carries a canonical plus Open Graph/Twitter card tags.

## Durable storage & APIs (M2)

- **SQLite store**: Persisted at `STUBHEAD_DB_PATH` (default `<STUBHEAD_DATA_DIR>/stubhead.db`, falling back to `~/.local/share/stubhead/stubhead.db`) with `0700` directory mode and WAL mode enabled. Legacy `issued-licences.json` files are automatically migrated when the `licences` table is empty.
- **Datasets**: Uploaded `.sav`/`.zsav` files (max 100 MB) and demo sessions expire after 1 hour; when `STUBHEAD_DATA_DIR` is set, datasets are stored under `<STUBHEAD_DATA_DIR>/datasets` and survive restarts while unexpired.
- **Stripe webhooks (`POST /api/stripe-webhook`)**: Verifies timestamped HMAC-SHA256 signatures, deduplicates by event id in SQLite, issues licences on `checkout.session.completed`, renews on `invoice.paid`, and revokes licences (cascading to all team seats) on `charge.refunded`, `customer.subscription.deleted`, and canceled/unpaid `customer.subscription.updated`.
- **Auth (`GET /api/me`, `POST /api/activate`, `POST /api/logout`)**: Accepts either the `sh_licence` HttpOnly cookie or `Authorization: Bearer SBH1...` header; enforces both cryptographic Ed25519 verification and SQLite revocation status.
- **Team seats (`/api/team/seats`)**: Active Team (5 seats) and Site (unlimited) parent licence holders can list, mint signed `SBH1` seat keys, and revoke seats.
- **Saved projects (`/api/projects`)**: Authenticated users can create, list, update, and delete saved syntax scripts with strict per-owner isolation.
- **Batch & Export (`/api/batch`, `/api/export`)**: Run `.sav` uploads or loaded datasets headlessly over HTTP with Bearer or cookie auth (CSV/HTML persisted in `batch_jobs`), and export runs directly to `.xlsx`, `.spv`, `.html`, `.pdf`, or `.csv`.

## Enterprise, Email & Trust Surface (M4)

- **Site-tier OIDC SSO (`GET/PUT /api/sso/config`, `GET /api/sso/login?org=<slug>`, `GET /api/sso/callback`)**: Site-tier (£4,900/yr) parent licence holders configure an OIDC provider (Authorization Code + PKCE S256, single-use `state`/`nonce` stored in `sso_states` with 10-min TTL, RS256 JWKS or HS256 Web Crypto ID-token verification, `iss`/`aud`/`exp`/`nonce` and `allowedDomain` checks). Callback mints or reuses an active internal Site seat `SBH1` key and sets the `HttpOnly` `sh_licence` cookie.
- **Transactional receipt & licence email (`site/email.ts`, `POST /api/licence/resend`)**: Dispatched on new `checkout.session.completed` issuance and on rate-limited `POST /api/licence/resend` (`From`/`Reply-To: support@stubhead.com`). Controlled by `STUBHEAD_EMAIL_SINK_DIR` (local JSON dry-run sink, highest precedence for tests), `STUBHEAD_EMAIL_WEBHOOK_URL`, or `STUBHEAD_FASTMAIL_TOKEN` (Fastmail JMAP). Unconfigured deployments log a one-line notice and never fail checkout.
- **Distribution & Support pages**: `/download` (`site/public/download.html`) lists Linux/macOS/Windows CLI & Desktop releases, VS Code (`stubhead.stubhead-sps`), Python SDK (`plugins/python/`), and 3-step offline `SBH1` activation; `/support` (`site/public/support.html`) publishes ALGD LTD's SLA-free support policy.
