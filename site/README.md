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

## Durable storage & APIs (M2)

- **SQLite store**: Persisted at `STUBHEAD_DB_PATH` (default `<STUBHEAD_DATA_DIR>/stubhead.db`, falling back to `~/.local/share/stubhead/stubhead.db`) with `0700` directory mode and WAL mode enabled. Legacy `issued-licences.json` files are automatically migrated when the `licences` table is empty.
- **Datasets**: Uploaded `.sav`/`.zsav` files (max 100 MB) and demo sessions expire after 1 hour; when `STUBHEAD_DATA_DIR` is set, datasets are stored under `<STUBHEAD_DATA_DIR>/datasets` and survive restarts while unexpired.
- **Stripe webhooks (`POST /api/stripe-webhook`)**: Verifies timestamped HMAC-SHA256 signatures, deduplicates by event id in SQLite, issues licences on `checkout.session.completed`, renews on `invoice.paid`, and revokes licences (cascading to all team seats) on `charge.refunded`, `customer.subscription.deleted`, and canceled/unpaid `customer.subscription.updated`.
- **Auth (`GET /api/me`, `POST /api/activate`, `POST /api/logout`)**: Accepts either the `sh_licence` HttpOnly cookie or `Authorization: Bearer SBH1...` header; enforces both cryptographic Ed25519 verification and SQLite revocation status.
- **Team seats (`/api/team/seats`)**: Active Team (5 seats) and Site (unlimited) parent licence holders can list, mint signed `SBH1` seat keys, and revoke seats.
- **Saved projects (`/api/projects`)**: Authenticated users can create, list, update, and delete saved syntax scripts with strict per-owner isolation.
- **Batch & Export (`/api/batch`, `/api/export`)**: Run `.sav` uploads or loaded datasets headlessly over HTTP with Bearer or cookie auth (CSV/HTML persisted in `batch_jobs`), and export runs directly to `.xlsx`, `.spv`, `.html`, or `.csv`.
