// Stubhead licence mailer (Cloudflare Worker).
//
//   POST /send    Authorization: Bearer <MAILER_TOKEN>
//                 body: the RenderedEmail JSON from site/email.ts ({to, subject, text, html, ...})
//   GET  /health  {ok, token, binding} booleans only
//
// The sender is fixed (licence@stubhead.com, reply-to support@stubhead.com) and only licence
// mail is carried: the text must contain a signed SBH1 key. So a leaked token cannot turn this
// into a general relay. Nothing about the recipient or the body is logged (the body holds a key).

export const FROM = { email: 'licence@stubhead.com', name: 'Stubhead' };
export const REPLY_TO = 'support@stubhead.com';
const MAX_BODY = 128 * 1024;
const EMAIL_RE = /^[^\s@,;<>"]+@[^\s@,;<>"]+\.[^\s@,;<>"]+$/;
const SBH1_RE = /SBH1\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}/;

const json = (body, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json', 'cache-control': 'no-store' } });

export function tokenMatches(header, expected) {
  if (!expected || typeof header !== 'string' || !header.startsWith('Bearer ')) return false;
  const a = new TextEncoder().encode(header.slice(7));
  const b = new TextEncoder().encode(expected);
  let diff = a.length ^ b.length;
  for (let i = 0; i < Math.max(a.length, b.length); i++) diff |= (a[i] ?? 0) ^ (b[i] ?? 0);
  return diff === 0;
}

/** Validate the posted email; returns {msg} or {error}. */
export function parseMessage(body) {
  if (!body || typeof body !== 'object') return { error: 'bad_json' };
  const { to, subject, text, html } = body;
  if (typeof to !== 'string' || to.length > 254 || !EMAIL_RE.test(to.trim())) return { error: 'bad_recipient' };
  if (typeof subject !== 'string' || !subject.trim() || subject.length > 200 || /[\r\n]/.test(subject)) return { error: 'bad_subject' };
  if (typeof text !== 'string' || !text.trim() || text.length > 32_000) return { error: 'bad_text' };
  if (html !== undefined && (typeof html !== 'string' || html.length > 96_000)) return { error: 'bad_html' };
  if (!SBH1_RE.test(text)) return { error: 'not_licence_mail' };
  return { msg: { to: to.trim(), from: FROM, replyTo: REPLY_TO, subject, text, ...(html ? { html } : {}) } };
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.pathname === '/health' && request.method === 'GET') {
      return json({ ok: Boolean(env.MAILER_TOKEN && env.EMAIL), token: Boolean(env.MAILER_TOKEN), binding: Boolean(env.EMAIL) });
    }
    if (url.pathname !== '/send') return json({ error: 'not_found' }, 404);
    if (request.method !== 'POST') return json({ error: 'method_not_allowed' }, 405);
    if (!env.MAILER_TOKEN || !env.EMAIL) return json({ error: 'not_configured' }, 503);
    if (!tokenMatches(request.headers.get('authorization'), env.MAILER_TOKEN)) return json({ error: 'unauthorized' }, 401);

    const raw = await request.text();
    if (raw.length > MAX_BODY) return json({ error: 'too_large' }, 413);
    let body;
    try { body = JSON.parse(raw); } catch { return json({ error: 'bad_json' }, 400); }
    const { msg, error } = parseMessage(body);
    if (error) return json({ error }, 400);

    try {
      const res = await env.EMAIL.send(msg);
      return json({ sent: true, messageId: res?.messageId ?? null });
    } catch (err) {
      // Error codes from the binding (e.g. E_SENDER_DOMAIN_NOT_AVAILABLE) carry no personal data.
      console.log(`[mailer] send failed: ${err?.code || err?.name || 'error'}: ${String(err?.message || '').slice(0, 200)}`);
      return json({ sent: false, error: err?.code || 'send_failed' }, 502);
    }
  },
};
