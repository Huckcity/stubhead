// Lightweight browser error reporter -> Lookout (/err -> Grafana Cloud Loki). Capped at 5 per page load.
(() => {
  if (typeof window === 'undefined' || typeof fetch !== 'function') return;
  let sent = 0;
  const send = (type, msg, src, line, col, stack) => {
    if (!msg || ++sent > 5) return;
    fetch('https://lookout.adam-p-gibbons.workers.dev/err', {
      method: 'POST', mode: 'cors', keepalive: true,
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ type, msg: String(msg).slice(0, 500), src, line, col, stack: stack ? String(stack).slice(0, 1500) : undefined, path: location.pathname }),
    }).catch(() => {});
  };
  window.addEventListener('error', (e) => send('error', e.message, e.filename, e.lineno, e.colno, e.error?.stack));
  window.addEventListener('unhandledrejection', (e) => {
    const r = e.reason;
    send('unhandledrejection', r?.message || String(r || 'unhandled rejection'), undefined, undefined, undefined, r?.stack);
  });
})();
