import { mkdir } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { join } from "node:path";

export type EmailTier = "pro" | "team" | "site";

export type LicenceEmailPayload = {
  to: string;
  tier: EmailTier;
  tierName: string;
  tierPrice: string;
  licenceKey: string;
  expiresAt: number;
  sessionId?: string;
  reason?: "checkout" | "resend";
  publicOrigin?: string;
};

export type RenderedEmail = {
  to: string;
  from: string;
  replyTo: string;
  subject: string;
  text: string;
  html: string;
  sentAt: string;
};

export type EmailDispatchResult = {
  sent: boolean;
  transport: "sink" | "webhook" | "fastmail" | "none";
  filePath?: string;
};

const SUPPORT_ADDRESS = "support@stubhead.com";
const BILLING_PORTAL_URL = "https://billing.stripe.com/p/login/3cI3cwcS0c3Lbc5ceh9fW00";
const LEGAL_FOOTER_TEXT =
  "ALGD LTD, company number NI744090, 121 Glencam Road, Omagh, Tyrone, BT79 7HB, United Kingdom.";

function escapeHtml(value: string): string {
  return value.replace(/[&<>"']/g, (ch) => {
    if (ch === "&") return "&amp;";
    if (ch === "<") return "&lt;";
    if (ch === ">") return "&gt;";
    if (ch === '"') return "&quot;";
    return "&#39;";
  });
}

export function renderLicenceEmail(input: LicenceEmailPayload): RenderedEmail {
  const sentAt = new Date().toISOString();
  const origin = (input.publicOrigin || "https://stubhead.com").replace(/\/+$/, "");
  const expiryDate = input.expiresAt > 0 ? new Date(input.expiresAt * 1000).toISOString().slice(0, 10) : "Perpetual";
  const isResend = input.reason === "resend";
  const subject = isResend
    ? `Your Stubhead ${input.tierName} licence key (copy)`
    : `Your Stubhead ${input.tierName} licence key & receipt`;
  const resendUrl = input.sessionId
    ? `${origin}/resend?session_id=${encodeURIComponent(input.sessionId)}`
    : `${origin}/`;

  const textLines = [
    `Stubhead — ${input.tierName} Licence (${input.tierPrice})`,
    "",
    isResend
      ? `Here is a copy of your active Stubhead ${input.tierName} licence key for ${input.to}.`
      : `Thank you for subscribing to Stubhead ${input.tierName} (${input.tierPrice}). Your signed offline SBH1 licence key for ${input.to} is below.`,
    "",
    `Tier: ${input.tierName} (${input.tierPrice})`,
    `Licensed to: ${input.to}`,
    `Valid until: ${expiryDate}`,
    ...(input.sessionId ? [`Order reference: ${input.sessionId}`] : []),
    "",
    "SBH1 LICENCE KEY:",
    input.licenceKey,
    "",
    "Activate in 3 steps:",
    `  1. Download Stubhead CLI or Desktop: ${origin}/download`,
    `  2. Activate offline: stubhead licence activate "${input.licenceKey}"`,
    "  3. Check status:     stubhead licence status",
    "",
    `Web workbench sign-in: ${origin}/ (click "Sign in" and paste the key above).`,
    `Retrieve this key anytime: ${resendUrl}`,
    `Manage billing or cancel anytime: ${BILLING_PORTAL_URL}`,
    `Support (best-effort, SLA-free): ${origin}/support or reply directly to ${SUPPORT_ADDRESS}`,
    "",
    "--",
    LEGAL_FOOTER_TEXT,
  ];
  const text = textLines.join("\n");

  const html = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>${escapeHtml(subject)}</title></head>
<body style="margin:0;padding:24px;background:#f5f2e9;color:#1c2a26;font-family:Georgia,'Times New Roman',serif;line-height:1.55;">
  <div style="max-width:620px;margin:0 auto;background:#fffdf7;border:1px solid #d4d0c3;padding:28px;">
    <p style="margin:0 0 8px;font-family:Consolas,monospace;font-size:11px;letter-spacing:0.08em;color:#596760;text-transform:uppercase;">STUBHEAD / ${escapeHtml(input.tierName.toUpperCase())} LICENCE</p>
    <h1 style="margin:0 0 14px;font-size:26px;font-weight:400;color:#1c2a26;">${isResend ? "Your Stubhead licence key." : "Payment received. Your key is ready."}</h1>
    <p style="margin:0 0 16px;font-size:15px;color:#596760;">A signed <strong>${escapeHtml(input.tierName)}</strong> licence (${escapeHtml(input.tierPrice)}) is active for <strong style="color:#1c2a26;">${escapeHtml(input.to)}</strong>, valid until <strong>${escapeHtml(expiryDate)}</strong>.</p>
    <div style="border:1px solid #00634f;background:#fbfaf5;padding:14px;margin:0 0 18px;">
      <p style="margin:0 0 6px;font-family:Consolas,monospace;font-size:10px;letter-spacing:0.08em;color:#004b3d;">LICENCE KEY / SBH1</p>
      <pre style="margin:0;white-space:pre-wrap;word-break:break-all;font-family:Consolas,monospace;font-size:12px;color:#1c2a26;">${escapeHtml(input.licenceKey)}</pre>
    </div>
    <p style="margin:0 0 8px;font-size:14px;color:#1c2a26;"><strong>Activate offline in 3 steps:</strong></p>
    <ol style="margin:0 0 18px;padding-left:20px;font-size:14px;color:#596760;">
      <li>Download the CLI or Desktop app at <a href="${escapeHtml(origin)}/download" style="color:#00634f;">${escapeHtml(origin)}/download</a>.</li>
      <li>Run <code style="font-family:Consolas,monospace;background:#eeeade;padding:1px 4px;color:#1c2a26;">stubhead licence activate "&lt;your-key&gt;"</code> (or paste it into Sign in on <a href="${escapeHtml(origin)}/" style="color:#00634f;">stubhead.com</a>).</li>
      <li>Confirm with <code style="font-family:Consolas,monospace;background:#eeeade;padding:1px 4px;color:#1c2a26;">stubhead licence status</code>.</li>
    </ol>
    <p style="margin:0 0 18px;font-size:13px;color:#596760;">
      <a href="${escapeHtml(resendUrl)}" style="color:#00634f;">Open resend page</a> &middot;
      <a href="${BILLING_PORTAL_URL}" style="color:#00634f;">Stripe billing portal</a> &middot;
      <a href="${escapeHtml(origin)}/support" style="color:#00634f;">Support policy</a>
    </p>
    <hr style="border:0;border-top:1px solid #d4d0c3;margin:18px 0;">
    <p style="margin:0;font-family:system-ui,sans-serif;font-size:11px;color:#636e68;">
      Reply directly to <a href="mailto:${SUPPORT_ADDRESS}" style="color:#00634f;">${SUPPORT_ADDRESS}</a> with any questions.<br>
      ${escapeHtml(LEGAL_FOOTER_TEXT)}
    </p>
  </div>
</body>
</html>`;

  return {
    to: input.to,
    from: SUPPORT_ADDRESS,
    replyTo: SUPPORT_ADDRESS,
    subject,
    text,
    html,
    sentAt,
  };
}

export function isEmailConfigured(): boolean {
  return Boolean(
    Bun.env.STUBHEAD_EMAIL_SINK_DIR?.trim() ||
      Bun.env.STUBHEAD_EMAIL_WEBHOOK_URL?.trim() ||
      Bun.env.STUBHEAD_FASTMAIL_TOKEN?.trim(),
  );
}

async function sendViaFastmailJmap(email: RenderedEmail, token: string): Promise<void> {
  const sessionRes = await fetch("https://api.fastmail.com/jmap/session", {
    headers: { Authorization: `Bearer ${token}` },
    signal: AbortSignal.timeout(10_000),
  });
  if (!sessionRes.ok) {
    throw new Error(`Fastmail JMAP session failed with status ${sessionRes.status}`);
  }
  const session = (await sessionRes.json()) as {
    apiUrl?: string;
    primaryAccounts?: Record<string, string>;
  };
  const apiUrl = session.apiUrl;
  const accountId = session.primaryAccounts?.["urn:ietf:params:jmap:mail"];
  if (!apiUrl || !accountId) {
    throw new Error("Fastmail JMAP session did not return apiUrl and mail accountId.");
  }

  const lookupRes = await fetch(apiUrl, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      using: ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail", "urn:ietf:params:jmap:submission"],
      methodCalls: [
        ["Identity/get", { accountId }, "id0"],
        ["Mailbox/get", { accountId }, "mb0"],
      ],
    }),
    signal: AbortSignal.timeout(10_000),
  });
  if (!lookupRes.ok) {
    throw new Error(`Fastmail JMAP identity/mailbox lookup failed with status ${lookupRes.status}`);
  }
  const lookup = (await lookupRes.json()) as {
    methodResponses?: Array<[string, Record<string, unknown>, string]>;
  };
  const identities = (lookup.methodResponses?.[0]?.[1]?.list as Array<{ id: string; email: string }> | undefined) || [];
  const mailboxes = (lookup.methodResponses?.[1]?.[1]?.list as Array<{ id: string; role?: string }> | undefined) || [];

  const identity =
    identities.find((item) => item.email.toLowerCase() === email.from.toLowerCase()) || identities[0];
  const draftsBox = mailboxes.find((box) => box.role === "drafts") || mailboxes[0];
  const sentBox = mailboxes.find((box) => box.role === "sent");
  if (!identity || !draftsBox) {
    throw new Error("Fastmail account is missing a sending identity or drafts mailbox.");
  }

  const submitRes = await fetch(apiUrl, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      using: ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail", "urn:ietf:params:jmap:submission"],
      methodCalls: [
        [
          "Email/set",
          {
            accountId,
            create: {
              draft1: {
                mailboxIds: { [draftsBox.id]: true },
                from: [{ name: "Stubhead", email: email.from }],
                replyTo: [{ name: "Stubhead Support", email: email.replyTo }],
                to: [{ email: email.to }],
                subject: email.subject,
                textBody: [{ partId: "text", type: "text/plain" }],
                htmlBody: [{ partId: "html", type: "text/html" }],
                bodyValues: {
                  text: { value: email.text },
                  html: { value: email.html },
                },
              },
            },
          },
          "e0",
        ],
        [
          "EmailSubmission/set",
          {
            accountId,
            create: {
              sub1: {
                identityId: identity.id,
                emailId: "#draft1",
              },
            },
            ...(sentBox
              ? {
                  onSuccessUpdateEmail: {
                    "#sub1": {
                      [`mailboxIds/${draftsBox.id}`]: null,
                      [`mailboxIds/${sentBox.id}`]: true,
                    },
                  },
                }
              : {}),
          },
          "s0",
        ],
      ],
    }),
    signal: AbortSignal.timeout(15_000),
  });
  if (!submitRes.ok) {
    throw new Error(`Fastmail JMAP submission failed with status ${submitRes.status}`);
  }
}

export async function sendLicenceEmail(input: LicenceEmailPayload): Promise<EmailDispatchResult> {
  const email = renderLicenceEmail(input);

  // 1. Test / dry-run sink ALWAYS takes precedence so dev/test never emails real users.
  const sinkDir = Bun.env.STUBHEAD_EMAIL_SINK_DIR?.trim();
  if (sinkDir) {
    await mkdir(sinkDir, { recursive: true, mode: 0o700 });
    const filename = `${Date.now()}-${randomUUID()}.json`;
    const filePath = join(sinkDir, filename);
    await Bun.write(filePath, `${JSON.stringify(email, null, 2)}\n`);
    return { sent: true, transport: "sink", filePath };
  }

  // 2. Production HTTP webhook / SES bridge transport.
  const webhookUrl = Bun.env.STUBHEAD_EMAIL_WEBHOOK_URL?.trim();
  if (webhookUrl) {
    const headers: Record<string, string> = { "Content-Type": "application/json" };
    const webhookToken = Bun.env.STUBHEAD_EMAIL_WEBHOOK_TOKEN?.trim();
    if (webhookToken) headers.Authorization = `Bearer ${webhookToken}`;
    const res = await fetch(webhookUrl, {
      method: "POST",
      headers,
      body: JSON.stringify(email),
      signal: AbortSignal.timeout(10_000),
    });
    if (!res.ok) {
      throw new Error(`Email webhook responded with status ${res.status}`);
    }
    return { sent: true, transport: "webhook" };
  }

  // 3. Production Fastmail JMAP transport.
  const fastmailToken = Bun.env.STUBHEAD_FASTMAIL_TOKEN?.trim();
  if (fastmailToken) {
    await sendViaFastmailJmap(email, fastmailToken);
    return { sent: true, transport: "fastmail" };
  }

  // 4. Unconfigured: log a clean one-line notice without leaking keys and never crash checkout.
  console.log(`[email] No mail transport configured; skipped ${input.reason || "checkout"} email for tier=${input.tier}`);
  return { sent: false, transport: "none" };
}
