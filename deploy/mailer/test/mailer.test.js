import { describe, expect, test } from 'bun:test';
import worker, { FROM, REPLY_TO, parseMessage, tokenMatches } from '../src/index.js';
import { renderLicenceEmail } from '../../../site/email.ts';

const TOKEN = 't'.repeat(64);
const KEY = `SBH1.${'a'.repeat(40)}.${'b'.repeat(86)}`;
const rendered = () =>
  renderLicenceEmail({
    to: 'buyer@example.org', tier: 'pro', tierName: 'Pro', tierPrice: '£390/yr',
    licenceKey: KEY, expiresAt: 1830000000, sessionId: 'cs_test_123', reason: 'checkout',
  });

function fakeEnv({ token = TOKEN, fail } = {}) {
  const sent = [];
  return {
    sent,
    env: {
      MAILER_TOKEN: token,
      EMAIL: { async send(m) { if (fail) { const e = new Error('nope'); e.code = fail; throw e; } sent.push(m); return { messageId: 'm-1' }; } },
    },
  };
}
const post = (body, headers = { authorization: `Bearer ${TOKEN}` }) =>
  new Request('https://mailer.test/send', { method: 'POST', headers, body: typeof body === 'string' ? body : JSON.stringify(body) });

describe('stubhead mailer', () => {
  test('sends a real rendered licence email from the fixed sender', async () => {
    const { env, sent } = fakeEnv();
    const res = await worker.fetch(post(rendered()), env);
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ sent: true, messageId: 'm-1' });
    expect(sent).toHaveLength(1);
    expect(sent[0].to).toBe('buyer@example.org');
    expect(sent[0].from).toEqual(FROM);
    expect(sent[0].replyTo).toBe(REPLY_TO);
    expect(sent[0].text).toContain(KEY);
    expect(sent[0].html).toContain('Stubhead');
  });

  test('ignores a caller-supplied from address', async () => {
    const { env, sent } = fakeEnv();
    await worker.fetch(post({ ...rendered(), from: 'ceo@bank.example' }), env);
    expect(sent[0].from).toEqual(FROM);
  });

  test('rejects missing or wrong tokens', async () => {
    const { env, sent } = fakeEnv();
    expect((await worker.fetch(post(rendered(), {}), env)).status).toBe(401);
    expect((await worker.fetch(post(rendered(), { authorization: `Bearer ${TOKEN}x` }), env)).status).toBe(401);
    expect(sent).toHaveLength(0);
  });

  test('refuses to run without a token or binding', async () => {
    const res = await worker.fetch(post(rendered()), { EMAIL: fakeEnv().env.EMAIL });
    expect(res.status).toBe(503);
  });

  test('only carries licence mail', async () => {
    const { env, sent } = fakeEnv();
    const res = await worker.fetch(post({ ...rendered(), text: 'Buy cheap watches' }), env);
    expect(res.status).toBe(400);
    expect((await res.json()).error).toBe('not_licence_mail');
    expect(sent).toHaveLength(0);
  });

  test('validates recipient and subject', () => {
    expect(parseMessage({ ...rendered(), to: 'a@b.com, c@d.com' }).error).toBe('bad_recipient');
    expect(parseMessage({ ...rendered(), subject: 'x\r\nBcc: z@z.com' }).error).toBe('bad_subject');
    expect(parseMessage(null).error).toBe('bad_json');
  });

  test('reports binding failures as 502 without leaking the body', async () => {
    const { env } = fakeEnv({ fail: 'E_SENDER_DOMAIN_NOT_AVAILABLE' });
    const res = await worker.fetch(post(rendered()), env);
    expect(res.status).toBe(502);
    expect(await res.json()).toEqual({ sent: false, error: 'E_SENDER_DOMAIN_NOT_AVAILABLE' });
  });

  test('bad JSON, wrong method, unknown path, health', async () => {
    const { env } = fakeEnv();
    expect((await worker.fetch(post('{nope'), env)).status).toBe(400);
    expect((await worker.fetch(new Request('https://mailer.test/send'), env)).status).toBe(405);
    expect((await worker.fetch(new Request('https://mailer.test/'), env)).status).toBe(404);
    const h = await worker.fetch(new Request('https://mailer.test/health'), env);
    expect(await h.json()).toEqual({ ok: true, token: true, binding: true });
  });

  test('token comparison', () => {
    expect(tokenMatches(`Bearer ${TOKEN}`, TOKEN)).toBe(true);
    expect(tokenMatches(`Bearer ${TOKEN}`, '')).toBe(false);
    expect(tokenMatches(TOKEN, TOKEN)).toBe(false);
  });
});
