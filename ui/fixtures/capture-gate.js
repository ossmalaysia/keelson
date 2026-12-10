// Screenshot matrix for the "Sign-in gate" card on Settings > Remote access (see docs/ui.md, "Changing it").
// Paste into the Playwright MCP tool `browser_run_code_unsafe` with any Keelson server running, signed in
// once as an owner (OWNER / PASSWORD below). The remote-access answers are made up: no tunnel, no
// Cloudflare. The service worker is kept off and each screen is loaded fresh.
// Writes gate-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureGate = async (page) => {
  const OUT = '';                                 // set me, e.g. '/path/to/scratch/' (must exist, end with /)
  if (!OUT) throw new Error('set OUT to a folder for the screenshots first');
  const BASE = 'http://127.0.0.1:18470/';
  const OWNER = 'owner', PASSWORD = 'paste the password `keelson user add` printed';
  const log = [];
  const wait = (ms) => page.waitForTimeout(ms || 500);
  page.on('dialog', d => { log.push('native ' + d.type() + ': ' + d.message()); d.dismiss(); });
  page.on('pageerror', e => log.push('page error: ' + e));
  await page.goto(BASE); await wait(800);
  await page.evaluate(async () => { for (const k of await caches.keys()) await caches.delete(k); for (const r of await navigator.serviceWorker.getRegistrations()) await r.unregister(); });
  await page.goto(BASE); await wait(800);
  if (await page.$('input[type=password]')) {
    await page.locator('input').nth(0).fill(OWNER); await page.fill('input[type=password]', PASSWORD);
    await page.keyboard.press('Enter'); await wait(1500);
  }
  // times relative to now, so the screen reads "2 minutes ago" whenever this runs
  const ago = (min) => new Date(Date.now() - min * 60000).toISOString();
  const base = { available: true, mode: 'named', source: 'settings', public_url: 'https://crm.example.test', running: true, connected: true, healthy: true,
    restarts: 0, last_restart: ago(60 * 26), port: 18470, can_change: false, change_note: 'Changes can only be made on the computer running Keelson.' };
  const note = 'Informational only.';
  const STATES = {
    'seen-ai-open': { ...base, gate: { seen: true, kind: 'cloudflare-access', last_seen_at: ago(2), ai_paths_open_last_at: ago(5), watching_since: ago(60 * 26), note } },
    'seen-no-ai': { ...base, gate: { seen: true, kind: 'cloudflare-access', last_seen_at: ago(2), ai_paths_open_last_at: null, watching_since: ago(60 * 3), note } },
    'not-seen': { ...base, gate: { seen: false, kind: null, last_seen_at: null, ai_paths_open_last_at: null, watching_since: ago(40), note } },
    // remote access off here (cloudflared may still run as its own service in front)
    'off-not-seen': { ...base, mode: 'off', public_url: null, running: false, connected: false, healthy: false, gate: { seen: false, kind: null, last_seen_at: null, ai_paths_open_last_at: null, watching_since: ago(40), note } },
  };
  let cur = STATES['not-seen'];
  await page.route('**/api/v1/remote-access', route => route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(cur) }));
  for (const [name, st] of Object.entries(STATES)) for (const [w, h] of [[390, 844], [1280, 900]]) for (const cs of ['light', 'dark']) {
    cur = st;
    await page.setViewportSize({ width: w, height: h }); await page.emulateMedia({ colorScheme: cs });
    await page.goto(BASE + '#/Settings'); await wait(300); await page.goto(BASE + '#/Remote'); await wait(900);
    const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    if (over > 0) log.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
    const text = await page.evaluate(() => document.body.innerText);
    if (/cf-access|CF_Authorization/i.test(text)) log.push(`${name}: a header name shows on the screen`);
    await page.screenshot({ path: `${OUT}gate-${name}-${w}-${cs}.png`, fullPage: true });
  }
  await page.unroute('**/api/v1/remote-access');
  return log.length ? log.join('\n') : 'ok: ' + Object.keys(STATES).length + ' states';
}
