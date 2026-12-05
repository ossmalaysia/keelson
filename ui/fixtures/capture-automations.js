// Screenshot matrix for every state of Build > Automations (see docs/ui.md, "Changing it").
// It answers the automation and record calls of the page itself, with made-up data, so nothing real is
// read or changed. Paste into the Playwright MCP tool `browser_run_code_unsafe` with any Keelson server
// running whose contract has the entities Mail, Customer, Contact and Deal, signed in once
// as an owner (OWNER / PASSWORD below).
// States: empty (no run failed), several (rules, some failed), after-again (Run again pressed on one),
// paused (a rule paused), error (an action refused, shown inside its card).
// Writes automations-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureAutomations = async (page) => {
  const OUT = ''; // set to a folder of your own for the screenshots (it must exist)
  if (!OUT) throw new Error('Set OUT to a folder for the screenshots first');
  const BASE = 'http://127.0.0.1:18471/';
  const OWNER = 'boss', PASSWORD = 'paste the password you gave `keelson user add`';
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
  // ---- made-up data
  const rules = () => [
    { name: 'file_mail', title: 'File a new mail on its customer', entity: 'Mail', trigger: 'created', paused: paused.has('file_mail'), runs: { done: 412, skipped: 38, failed: failed.filter(r => r.automation === 'file_mail').length } },
    { name: 'form_mail_deal', title: "Open a deal for a website contact form's mail", entity: 'Mail', trigger: 'changed filing', paused: paused.has('form_mail_deal'), runs: { done: 57, skipped: 3, failed: failed.filter(r => r.automation === 'form_mail_deal').length } },
    { name: 'deal_followup', title: 'Remind the owner of a quiet deal', entity: 'Deal', trigger: '3d after updated_at', paused: paused.has('deal_followup'), runs: { done: 12, skipped: 0, failed: 0 } },
  ];
  const all = [
    { id: 'r1', automation: 'file_mail', entity: 'Mail', record_id: 'm1', step: 1, attempts: 3, error: 'step 2: the Customer `c9` was not found, so the mail cannot be filed', updated_at: '2026-12-03T09:12:00Z', created_at: '2026-12-03T09:10:00Z' },
    { id: 'r2', automation: 'form_mail_deal', entity: 'Mail', record_id: 'm2', step: 0, attempts: 3, error: 'the mail has no sender address, so no contact can be found', updated_at: '2026-12-02T15:40:00Z', created_at: '2026-12-02T15:40:00Z' },
    { id: 'r3', automation: 'file_mail', entity: 'Mail', record_id: 'm3', step: 2, attempts: 1, error: 'Microsoft answered that the mailbox is busy; try again later', updated_at: '2026-11-28T08:00:00Z', created_at: '2026-11-28T08:00:00Z' },
  ];
  let failed = all.slice(), paused = new Set(), refuse = false;
  const json = (route, b, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });
  await page.route('**/api/v1/**', async route => {
    const u = new URL(route.request().url()), p = u.pathname.replace('/api/v1', ''), m = route.request().method();
    if (p === '/automations' && m === 'GET') return json(route, { items: rules() });
    if (p === '/automations/runs') return json(route, { items: failed, total: failed.length });
    let x = /^\/automations\/runs\/(\w+)\/retry$/.exec(p);
    if (x && m === 'POST') {
      if (refuse) return json(route, { error: { code: 'automation_changed', message: 'this run had made 1 of its actions when the automation was changed, so it cannot continue; the next change to the record fires the new version' } }, 409);
      failed = failed.filter(r => r.id !== x[1]); return json(route, { id: x[1], status: 'queued' });
    }
    x = /^\/automations\/(\w+)\/paused$/.exec(p);
    if (x && m === 'PUT') { const on = JSON.parse(route.request().postData()).paused; on ? paused.add(x[1]) : paused.delete(x[1]); return json(route, { name: x[1], paused: on }); }
    x = /^\/records\/Mail\/(\w+)$/.exec(p);
    if (x) return json(route, { id: x[1], _labels: { Mail: { [x[1]]: { m1: 'Quote for Alder Works', m2: 'Website form: Hello', m3: 'Re: delivery date' }[x[1]] } } });
    return route.continue();
  });
  const STATES = {
    empty: async () => { failed = []; },
    several: async () => { },
    'after-again': async () => { await page.getByRole('button', { name: 'Run again' }).first().click(); await wait(800); },
    paused: async () => { paused = new Set(['form_mail_deal']); },
    error: async () => { refuse = true; await page.getByRole('button', { name: 'Run again' }).first().click(); await wait(800); },
  };
  for (const [name, setup] of Object.entries(STATES)) for (const [w, h] of [[390, 844], [1280, 900]]) for (const cs of ['light', 'dark']) {
    failed = all.slice(); paused = new Set(); refuse = false;
    await page.setViewportSize({ width: w, height: h }); await page.emulateMedia({ colorScheme: cs });
    await page.goto(BASE + '#/Settings'); await wait(300);
    if (name === 'empty') failed = []; if (name === 'paused') paused = new Set(['form_mail_deal']);
    await page.goto(BASE + '#/Automations'); await wait(1000);
    await setup(); await wait(300);
    const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    if (over > 0) log.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
    const tall = await page.evaluate(() => document.getElementById('main').scrollHeight + 160);
    await page.setViewportSize({ width: w, height: Math.min(tall, 7000) }); await wait(300);
    await page.screenshot({ path: `${OUT}automations-${name}-${w}-${cs}.png` });
  }
  await page.unroute('**/api/v1/**');
  return log.length ? log.join('\n') : 'ok: ' + Object.keys(STATES).length + ' states';
}
