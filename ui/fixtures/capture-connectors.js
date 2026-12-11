// Screenshot matrix for every state of Settings > Connectors (see docs/ui.md, "Changing it").
// The page's states need a Microsoft sign-in, so this answers the connector API calls itself:
// no mailbox, no network, made-up data only. Paste into the Playwright MCP tool
// `browser_run_code_unsafe` with any Keelson server running whose contract has a connector
// entity called Mail, signed in once as an owner (OWNER / PASSWORD below).
// Writes connectors-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureConnectors = async (page) => {
  const OUT = ''; // set to a folder of your own for the screenshots (it must exist)
  if (!OUT) throw new Error('Set OUT to a folder for the screenshots first');
  const BASE = 'http://127.0.0.1:18470/';
  const OWNER = 'owner', PASSWORD = 'paste the password `keelson user add` printed';
  const log = [];
  const wait = (ms) => page.waitForTimeout(ms || 500);
  page.on('dialog', d => { log.push('native ' + d.type() + ': ' + d.message()); d.dismiss(); });
  page.on('pageerror', e => log.push('page error: ' + e));
  await page.route('**/api/v1/meta', async route => {
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    const meta = await response.json();
    meta.entities.OutgoingMail = { title: 'Outgoing mail', sends: true };
    return route.fulfill({ response, json: meta });
  });
  await page.goto(BASE); await wait(800);
  await page.evaluate(async () => { for (const k of await caches.keys()) await caches.delete(k); for (const r of await navigator.serviceWorker.getRegistrations()) await r.unregister(); });
  await page.goto(BASE); await wait(800);
  if (await page.$('input[type=password]')) {
    await page.locator('input').nth(0).fill(OWNER); await page.fill('input[type=password]', PASSWORD);
    await page.keyboard.press('Enter'); await wait(1500);
  }
  const base = {
    entity: 'Mail', connector: 'microsoft365.mail', syncs: true, reason: null, running: false, enabled: true,
    auth: 'signin', signin_ready: true, connected: false, account: null, group_access: false, reconnect_needed: false,
    start_date: '2026-12-01', settings_complete: true, mailboxes: [],
    settings: { start_date: '2026-12-01', interval_minutes: 2, enabled: true, client_secret_set: false },
    last_run: null, last_success: null, last_error: null, last_counts: null,
    totals: { created: 0, updated: 0, removed: 0, failed: 0 }, failed_items: [], failed_count: 0, next_run: null,
  };
  const dana = { name: 'Dana Example', address: 'dana@example.test' };
  const boxes = [
    { address: 'team@example.test', kind: 'group', last_success: '2026-12-03T17:38:38Z', error: null },
    { address: 'accounts-payable-and-receivable@example.test', kind: 'user', last_success: null, error: 'Microsoft refused access to this mailbox (403 ErrorAccessDenied)' },
  ];
  const STATES = {
    'no-app-id': { c: { ...base, signin_ready: false, enabled: false, reason: 'sign-in needs a Microsoft app ID: no Microsoft app (client id) is set yet; enter it under Connection', settings: { interval_minutes: 2, enabled: false } }, connect: { state: 'not_connected' } },
    'not-connected': { c: { ...base, enabled: false, reason: 'not set up yet: sign in with Microsoft' }, connect: { state: 'not_connected' } },
    'waiting': { c: { ...base, reason: 'not connected: sign in with Microsoft' }, connect: { state: 'waiting', user_code: 'SRX5G3S56', verification_uri: 'https://microsoft.com/devicelogin', expires_at: '2026-12-04T02:00:00Z', interval: 5 } },
    'connected': { c: { ...base, connected: true, account: dana, group_access: true, mailboxes: boxes, last_run: '2026-12-03T17:44:46Z', last_success: '2026-12-03T17:44:46Z', next_run: '2026-12-03T17:46:46Z',
        last_counts: { created: 96, updated: 3, unchanged: 4, removed: 1, failed: 2 }, totals: { created: 120, updated: 3, removed: 1, failed: 2 }, failed_count: 2,
        failed_items: [{ id: 'team@example.test|AAQkADA3ZGU2MDJkLTc2MjktNDQyNC1iOGZmLWQ2OTQ4NGJjNmJjYwMkABAA0VeazVPcDEG-A-c5l2EcChAA|AAkALgAAAAAAHYQDEapmEc2byACqAC', error: 'Microsoft refused access to this item (403 ErrorAccessDenied)', at: '2026-12-03T17:38:38Z' },
          { id: 'accounts-payable-and-receivable@example.test|AAMkAD-made-up', error: 'Sender is not an email address', at: '2026-12-03T17:38:38Z' }] }, connect: { state: 'connected', account: dana } },
    'failing': { c: { ...base, connected: true, account: dana, reconnect_needed: true, mailboxes: [boxes[0]], reason: 'sign in again: Microsoft no longer accepts the saved sign-in', last_run: '2026-12-03T17:44:46Z', last_success: '2026-12-02T09:00:00Z',
        last_error: 'sign in again (the sign-in was revoked or its password changed)' }, connect: { state: 'connected', account: dana } },
    'send-only-failing': { c: { ...base, entity: 'OutgoingMail', syncs: false, connected: true, account: dana, reconnect_needed: true,
        reason: 'Microsoft no longer accepts the saved sign-in (a multi-factor sign-in is required again). Sign in again so emails can be sent.',
        can_send_from: [dana.address], settings: { send_from: [dana.address] } }, connect: { state: 'connected', account: dana } },
    'chooser': { c: { ...base, connected: true, account: dana, mailboxes: [], reason: 'no mailbox chosen yet' }, connect: { state: 'connected', account: dana }, chooser: true },
    // an alert about failed items, opened after they have all synced
    'recovered': { c: { ...base, connected: true, account: dana, group_access: true, mailboxes: [boxes[0]], last_run: '2026-12-03T17:44:46Z', last_success: '2026-12-03T17:44:46Z', next_run: '2026-12-03T17:46:46Z',
        totals: { created: 120, updated: 3, removed: 0, failed: 111 }, failed_count: 0, failed_items: [] }, connect: { state: 'connected', account: dana } },
    'rereading': { c: { ...base, connected: true, account: dana, group_access: true, mailboxes: [boxes[0]], last_success: '2026-12-03T17:44:46Z', last_run: '2026-12-03T17:44:46Z', rereading: 87 }, connect: { state: 'connected', account: dana } },
    'running': { c: { ...base, connected: true, account: dana, group_access: true, mailboxes: [boxes[0]], running: true, last_success: '2026-12-03T17:44:46Z', last_run: '2026-12-03T17:44:46Z' }, connect: { state: 'connected', account: dana } },
  };
  let cur = STATES['not-connected'];
  await page.route('**/api/v1/connectors**', async route => {
    const u = new URL(route.request().url()), p = u.pathname, json = (status, body) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
    if (p.endsWith('/connectors')) return json(200, { available: true, connectors: [cur.c] });
    if (p.endsWith('/sends')) return json(200, { items: [] });
    if (p.endsWith('/connect')) return json(200, cur.connect);
    if (p.endsWith('/reread')) return json(200, { entity: 'Mail', marked: 120, rereading: 120 });
    if (p.endsWith('/mailboxes')) {
      if (u.searchParams.get('verify')) return json(422, { error: { code: 'needs_admin', message: u.searchParams.get('verify') + ' cannot be opened with this sign-in yet. If it is a Microsoft 365 group, an administrator must sign in once to approve reading group mail. If it is a shared mailbox, ask for Full Access to it in Exchange.' } });
      return json(200, { account: dana, choices: [{ address: 'dana@example.test', name: 'Dana Example', kind: 'user', own: true }, { address: 'team@example.test', name: 'Team', kind: 'group', needs_admin: true }],
        groups_note: null, shared_hint: 'Shared mailboxes cannot be listed by Microsoft; type the address.' });
    }
    return json(200, cur.c);
  });
  for (const [name, st] of Object.entries(STATES)) for (const [w, h] of [[390, 844], [1280, 900]]) for (const cs of ['light', 'dark']) {
    cur = st;
    await page.setViewportSize({ width: w, height: h }); await page.emulateMedia({ colorScheme: cs });
    await page.goto(BASE + '#/Settings'); await wait(300); await page.goto(BASE + '#/Connectors'); await wait(900);
    if (st.chooser) {
      await page.getByRole('button', { name: 'Choose mailboxes' }).click(); await wait(500);
      await page.locator('input[type=email]').fill('billing@example.test');
      await page.getByRole('button', { name: 'Check', exact: true }).click(); await wait(500);
    }
    const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    if (over > 0) log.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
    await page.screenshot({ path: `${OUT}connectors-${name}-${w}-${cs}.png`, fullPage: true });
  }
  await page.unroute('**/api/v1/connectors**');
  await page.unroute('**/api/v1/meta');
  return log.length ? log.join('\n') : 'ok: ' + Object.keys(STATES).length + ' states';
}
