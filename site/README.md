# Stubhead workbench

Run the local app from the repository root:

```sh
cd site && bun server.ts
```

For a local Stripe sandbox checkout, enable the authenticated CLI fallback:

```sh
cd site && STUBHEAD_STRIPE_CLI_FALLBACK=1 bun server.ts
```

The Bun server binds to `0.0.0.0` on port `3000` by default; set `PORT` for another port. It serves `public/`, inspects `.sav` / `.zsav` uploads with `target/release/stubhead`, and runs syntax through that same binary using `run <script.sps> --data <dataset.sav>`. Uploads are capped at 100 MB and private temporary datasets expire after one hour. The seeded 500-case survey is `demo/demo.sav`.

The hosted tier config must provide all three values per tier: `STUBHEAD_PRICE_{PRO,TEAM,SITE}`, `STUBHEAD_PAYMENT_LINK_ID_{PRO,TEAM,SITE}`, and `STUBHEAD_PAYMENT_LINK_{PRO,TEAM,SITE}`. Startup validates that every unique price id maps to exactly one tier and refuses incomplete deployed configuration. Fly also requires `STUBHEAD_STRIPE_WEBHOOK_SECRET` and either `STUBHEAD_SIGNING_KEY_PEM` or `STUBHEAD_SIGNING_KEY_PATH`. `POST /api/stripe-webhook` verifies the timestamped Stripe HMAC, issues only paid, mapped tiers, handles paid renewal invoices, and is idempotent by event id. The authenticated Stripe CLI fallback is disabled unless `STUBHEAD_STRIPE_CLI_FALLBACK=1`; it is not needed to start the hosted server.

Issued keys are stored outside the repository at `~/.local/share/stubhead/issued-licences.json` with owner-only permissions; the signing key defaults to `~/.config/stubhead/licence-signing.pem`. The JSON store is local to the instance and is not yet backed by a durable volume; licence revocation is not implemented.
