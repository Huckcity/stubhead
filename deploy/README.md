# Deployment

Host: Fly app `stubhead`, region `lhr`, image built from `deploy/Dockerfile`
(Rust CLI + Bun server). `https://stubhead.fly.dev` until Adam buys
`stubhead.com`.

## One-time

```sh
flyctl apps create stubhead --org personal
flyctl secrets set --app stubhead \
  STUBHEAD_SIGNING_KEY_PEM="$(cat ~/.config/stubhead/licence-signing.pem)"
stripe webhook_endpoints create \
  -d "url=https://stubhead.fly.dev/api/stripe-webhook" \
  -d "enabled_events[]=checkout.session.completed" \
  -d "enabled_events[]=invoice.paid"
flyctl secrets set --app stubhead STUBHEAD_STRIPE_WEBHOOK_SECRET=whsec_...
```

## Deploy

```sh
flyctl deploy --remote-only --app stubhead
```

The image writes `STUBHEAD_SIGNING_KEY_PEM` to `/app/keys/signing.pem` at boot
and points `STUBHEAD_SIGNING_KEY_PATH` at it. Nothing else is required.

## Payment links

The sandbox links redirect to `https://stubhead.fly.dev/thanks?session_id={CHECKOUT_SESSION_ID}`.
Update them if the host changes:

```sh
stripe payment_links update plink_1UhzrIRCupACf0ZE6IHVx6Ak \
  -d "after_completion[type]=redirect" \
  -d "after_completion[redirect][url]=https://stubhead.fly.dev/thanks?session_id={CHECKOUT_SESSION_ID}"
```

## Smoke test

```sh
curl -s https://stubhead.fly.dev/ | head
curl -s https://stubhead.fly.dev/api/demo | head -c 200
# buy Pro with 4242 4242 4242 4242, then:
STUBHEAD_LICENCE='SBH1...' stubhead licence status
```

## Live cutover (Adam)

* domain `stubhead.com` (DNS via Cloudflare, cert issued),
* live Stripe objects (product + prices + links) and a live webhook endpoint,
* then `stripe-live` checklist before any card is charged.

## Licence email (`deploy/mailer`)

The Fly app has no mail transport of its own. Licence and resend emails go to a
small Cloudflare Worker, `stubhead-mailer`, which sends them through Cloudflare
Email Sending from `licence@stubhead.com` (reply-to `support@stubhead.com`).
The Worker fixes the sender and only accepts mail that carries an SBH1 key.

```sh
# once: stubhead.com must be onboarded to Email Sending
npx wrangler email sending enable stubhead.com
# deploy + shared token (never printed)
cd deploy/mailer && npx wrangler deploy
TOK=$(openssl rand -hex 32)
printf %s "$TOK" | npx wrangler secret put MAILER_TOKEN
flyctl secrets set --app stubhead \
  STUBHEAD_EMAIL_WEBHOOK_URL=https://stubhead-mailer.<subdomain>.workers.dev/send \
  STUBHEAD_EMAIL_WEBHOOK_TOKEN="$TOK"
```

`/healthz` then reports `email: true`. `GET /health` on the Worker reports
whether its token and binding are present.
