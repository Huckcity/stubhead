# Revenue state

Sandbox only (ALGD Tests, `acct_1UKdiKRCupACf0ZE`). Live objects need Adam's
approval; nothing live exists.

## Products and prices (Stripe sandbox)

| Tier | Price | Product | Price ID | Payment link |
|---|---|---|---|---|
| Pro | £390 / year / seat | `prod_VjSmX6z3HQw92g` | `price_1Uhzr4RCupACf0ZEfIdxmOML` | https://buy.stripe.com/test_eVq5kF1PH2IQ8h4aqI9Zm1k |
| Team | £1,500 / year (5 seats) | `prod_VjSmX6z3HQw92g` | `price_1UhzrARCupACf0ZEkruccuTN` | https://buy.stripe.com/test_7sY00l51TabigNAbuM9Zm1l |
| Site | £4,900 / year | `prod_VjSmX6z3HQw92g` | `price_1UhzrBRCupACf0ZE8ZKwwEl6` | https://buy.stripe.com/test_fZu6oJcul4QY7d02Yg9Zm1m |

Payment links redirect to `https://stubhead.fly.dev/thanks?session_id={CHECKOUT_SESSION_ID}`
until Adam approves the `stubhead.com` domain.

## Licence keys

* Ed25519 offline keys, format `SBH1.<b64url(payload)>.<b64url(sig)>`.
* Verification is in `crates/licence` with the public key compiled in.
* Signer: `bench/licence_sign.py` (private key at
  `~/.config/stubhead/licence-signing.pem`, never committed).
* CLI: `stubhead licence status|activate|verify`.
* Dev licence for judges: `bench/dev.licence` (gitignored), passed as
  `$STUBHEAD_LICENCE`.

## Proven (sandbox & automated `judge_web.py` 20/20)

1. Pro purchased on `stubhead.fly.dev` with card 4242 4242 4242 4242; Stripe
   redirected to `/thanks`.
2. The production webhook endpoint (`we_1Ui0dWRCupACf0ZEsQ7XA7s4`) verified the
   signature and issued the Ed25519 key server-side; `/thanks` showed it and
   `/resend` serves it again.
3. `stubhead licence verify` accepted the key; `/api/run` returns 402 without it
   and tables/SVG charts with it; the demo stays free.
4. **M2 durability & lifecycle (`web-hosted-m2` 20/20):**
   * SQLite store (`bun:sqlite`) survives full server restarts (Fly volume `/data/stubhead.db`).
   * `charge.refunded` immediately revokes the licence and rejects `/api/run` (403).
   * `customer.subscription.deleted` immediately revokes parent Team licence AND cascades revocation to all seat keys.
   * `customer.subscription.updated` handles tier upgrades and `unpaid`/`canceled` revocation.
   * Team seat management (`/api/team/seats`) enforces the 5-seat limit (6th seat returns 409) and immediate seat revocation + replacement.
   * Tenant-isolated Saved Projects (`/api/projects`) and Bearer-authenticated headless Batch API (`/api/batch`).

## Open

* Email delivery of the key (Fastmail) and customer portal link on the workbench.
* Live Stripe objects, `stubhead.com` domain, and code signing certificates (Adam's approval).
