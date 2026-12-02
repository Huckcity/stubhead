# Revenue state

**Live on https://stubhead.com** (ALGD shared Stripe account, `acct_1UKO7rISCz7PyaP9`,
approved by Adam on 2 Dec 2026).

## Live products and prices (Stripe live, `acct_1UKO7rISCz7PyaP9`)

| Tier | Price | Product | Price ID | Payment link ID | Payment link |
|---|---|---|---|---|---|
| Pro | £390 / year / seat | `prod_VjXDhjzAecNciv` | `price_1Ui48lISCz7PyaP9bRyOxlIQ` | `plink_1Ui48lISCz7PyaP925y2hgWO` | https://buy.stripe.com/4gM28saJS5Fn5RL9259fW0T |
| Team | £1,500 / year (5 seats) | `prod_VjXDhjzAecNciv` | `price_1Ui48lISCz7PyaP96oOsN8l3` | `plink_1Ui48mISCz7PyaP9z3UQmkI2` | https://buy.stripe.com/6oU6oIg4c2tb5RLdil9fW0U |
| Site | £4,900 / year | `prod_VjXDhjzAecNciv` | `price_1Ui48mISCz7PyaP9IBDeHwkF` | `plink_1Ui48nISCz7PyaP9bKVxFAS9` | https://buy.stripe.com/dRm28sbNW5Fndkd9259fW0V |

* **After-completion redirect:** `https://stubhead.com/thanks?session_id={CHECKOUT_SESSION_ID}`
* **Live webhook endpoint:** `we_1Ui48nISCz7PyaP9dTvsDY2e` → `https://stubhead.com/api/stripe-webhook` (`checkout.session.completed`, `invoice.paid`, `charge.refunded`, `customer.subscription.updated`, `customer.subscription.deleted`, `invoice.payment_failed`, `charge.dispute.created`). Secret stored in workstation secret store (`STUBHEAD_STRIPE_WEBHOOK_LIVE_SECRET`) and Fly (`STUBHEAD_STRIPE_WEBHOOK_SECRET`).
* **Live-mode guard:** `site/server.ts` requires `ALLOW_LIVE=1` whenever live payment links are configured, refuses mixed test/live links, logs mode at boot, and asserts `event.livemode === stripeLiveMode` on every webhook delivery.
* **Customer portal:** https://billing.stripe.com/p/login/3cI3cwcS0c3Lbc5ceh9fW00 (`bpc_1UKl8IISCz7PyaP9VM4DbGEn`).
* **Legal pages:** `/terms`, `/privacy`, `/refunds` (ALGD LTD, NI744090, `support@stubhead.com` via Cloudflare Email Routing).

## Sandbox objects (ALGD Tests, `acct_1UKdiKRCupACf0ZE`)

Kept for automated sandbox & `judge_web.py` testing:
* Pro: `price_1Uhzr4RCupACf0ZEfIdxmOML` / `plink_1UhzrIRCupACf0ZE6IHVx6Ak`
* Team: `price_1UhzrARCupACf0ZEkruccuTN` / `plink_1UhzrJRCupACf0ZES83j5P0w`
* Site: `price_1UhzrBRCupACf0ZE8ZKwwEl6` / `plink_1UhzrJRCupACf0ZEKEW8WuU4`
* Sandbox webhook: `we_1Ui0dWRCupACf0ZEsQ7XA7s4`

## Licence keys

* Ed25519 offline keys, format `SBH1.<b64url(payload)>.<b64url(sig)>`.
* Verification is in `crates/licence` with the public key compiled in.
* Signer: `bench/licence_sign.py` (private key at
  `~/.config/stubhead/licence-signing.pem`, never committed).
* CLI: `stubhead licence status|activate|verify`.

## Proven

1. End-to-end sandbox checkout, webhook issuance, renewal, refund revocation (`charge.refunded`), subscription cancellation cascade revocation (`customer.subscription.deleted`), Team 5-seat limit + revocation, SQLite durability across restarts, tenant-isolated Saved Projects, and Bearer-authenticated Batch API (`web-hosted-m2` 20/20).
2. Read-only verification of all live Stripe objects (`livemode: true`, `active: true`, exact GBP amounts, no trial mismatch, enabled live webhook endpoint on `https://stubhead.com/api/stripe-webhook`).
