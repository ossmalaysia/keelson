// Screenshot matrix for the "Merge a duplicate" dialog (see docs/ui.md, "Changing it").
// Paste into the Playwright MCP tool browser_run_code_unsafe with a Keelson server running.
// The API answers below are made up. No account is needed. The service worker is kept off and
// each screen is loaded fresh. Writes merge-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureMerge = async (page) => {
  const OUT = ''; // set to a folder of your own for the screenshots (it must exist)
  if (!OUT) throw new Error('Set OUT to a folder for the screenshots first');
  const BASE = 'http://127.0.0.1:18470/';
  const text = (title) => ({ type: 'text', title });
  const entities = {
    Account: { title: 'Account', label: 'name', list: ['name', 'city'], merge: { roles: ['admin'], drop: 'delete' }, can: { read: true, create: true, update: true, delete: true, merge: true },
      fields: { name: text('Name'), city: text('City'), phone: text('Phone'), website: text('Website'), old_codes: text('Merged codes') } },
    Person: { title: 'Person', label: 'name', fields: { name: text('Name'), email: text('Email'), account: { type: 'ref', entity: 'Account', title: 'Account' } } },
    Order: { title: 'Order', label: 'number', fields: { number: text('Number'), account: { type: 'ref', entity: 'Account', title: 'Account' } } },
  };
  const _labels = { Account: { a1: 'Example Supply', a2: 'Example Supply (duplicate)' } };
  const a1 = { id: 'a1', version: 1, name: 'Example Supply', city: 'Sampletown', phone: '', website: 'https://supply.example.test', old_codes: '', label: 'Example Supply', _labels };
  const a2 = { id: 'a2', version: 1, name: 'Example Supply (duplicate)', city: 'Demoville', phone: '+1 202 555 0142', website: '', old_codes: '', label: 'Example Supply (duplicate)', _labels };
  const side = (id, label) => ({ id, label });
  const plan = { entity: 'Account', keep: side('a1', a1.name), drop: side('a2', a2.name), fill: { phone: a2.phone }, keep_set: { old_codes: 'ES2' }, drop_action: 'delete', moves: [], collapse: [], warnings: [], can_confirm: true, confirm_token: 'made-up' };
  const full = { ...plan,
    moves: [{ entity: 'Order', field: 'account', count: 3, ids: ['o1', 'o2', 'o3'] }, { entity: 'Person', field: 'account', count: 1, ids: ['p3'] }],
    collapse: [{ entity: 'Person', from: 'p2', into: 'p1', key: 'email', value: 'contact@example.test', plan: { keep: side('p1', 'Contact One'), drop: side('p2', 'Contact Two'), moves: [], collapse: [] } }],
    warnings: ['4 records move to Example Supply.', 'The duplicate is deleted and cannot be brought back.'] };
  const STATES = {
    full,
    marked: { ...full, drop_action: { set: { name: 'Example Supply (duplicate) (merged)' } }, warnings: ['4 records move to Example Supply.'] },
    // a caller who may not read some of the linked records, links and names
    hidden: { ...full, keep: side('a1', null), drop: side('a2', null), moves: [{ entity: 'Order', count: 3, ids: [], hidden: 3 }, { entity: 'Person', field: 'account', count: 2, ids: ['p3'], hidden: 1 }],
      collapse: [{ entity: 'Person', from: 'p2', into: 'p1', key: 'email', plan: { keep: side('p1', null), drop: side('p2', null), moves: [], collapse: [], hidden_collapses: { Order: 1 } } }], hidden_collapses: { Person: 2 } },
    nothing: plan,
    key: { ...plan, can_confirm: false, confirm_token: null },
    refused: null,
  };
  let state = 'full';
  const answers = {
    '/auth/state': { claimed: true, signed_in: true }, '/whoami': { actor: 'Demo owner', scope: 'owner', is_user: true, sees_all_data: true },
    '/meta': { app: { title: 'Sample service' }, entities }, '/views': { items: [] }, '/automations': { items: [] },
    '/connectors/jobs': { items: [] }, '/inbox': { count: 0, items: [] }, '/notifications': { unread: 0, items: [] },
    '/records/Account/a1': a1, '/records/Account/a2': a2, '/records/Account': { items: [a1, a2], total: 2, _labels },
  };
  const errors = [];
  const onError = e => errors.push('page error: ' + e);
  page.on('pageerror', onError);
  const routeApi = async route => {
    const path = new URL(route.request().url()).pathname.slice('/api/v1'.length);
    const json = (value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
    if (path in answers) return json(answers[path]);
    if (path === '/records/Account/a1/merge') return STATES[state] ? json(STATES[state]) : json({ error: { code: 'refused', message: 'This account has a signed contract: keep it and merge the other one into it.' } }, 422);
    errors.push('Missing fixture for ' + path);
    return json({ error: { message: 'No fixture for this request.' } }, 404);
  };
  await page.addInitScript(() => { try { if (navigator.serviceWorker) navigator.serviceWorker.register = () => new Promise(() => {}); } catch (e) {} });
  await page.goto('about:blank');
  await page.context().route('**/api/v1/**', routeApi);
  try {
    for (const [w, h] of [[390, 2500], [1280, 1100]]) for (const cs of ['light', 'dark']) for (const name of ['start', ...Object.keys(STATES)]) {
      state = name;
      await page.setViewportSize({ width: w, height: h });
      await page.emulateMedia({ colorScheme: cs });
      await page.goto('about:blank'); await page.goto(BASE + '#/Account/a1');
      await page.evaluate(() => document.documentElement.removeAttribute('data-theme'));
      await page.waitForTimeout(500);
      // on a phone the button sits in the record's More menu
      const open = page.getByRole('button', { name: 'Merge a duplicate' });
      if (await open.isVisible()) await open.click();
      else { await page.locator('.action-bar-more').getByRole('button', { name: 'More' }).click(); await page.getByRole('menuitem', { name: 'Merge a duplicate' }).click(); }
      const dialog = page.getByRole('dialog');
      await page.waitForTimeout(300); // the dialog slides in
      if (name !== 'start') {
        const pick = dialog.locator('select, input').first();
        if (await pick.evaluate(e => e.tagName) === 'SELECT') await pick.selectOption('a2');
        else { await pick.click(); await page.getByRole('option', { name: /duplicate/ }).click(); }
        await dialog.getByRole('button', { name: 'Preview' }).click();
        await page.waitForTimeout(400);
        const said = await dialog.innerText();
        if (/\b(a1|a2|p1|p2|p3|o1)\b/.test(said)) errors.push(`${name} ${w} ${cs}: a raw id shows`);
        const ready = await dialog.getByRole('button', { name: 'Merge', exact: true }).isEnabled();
        if (ready !== !!STATES[name]?.can_confirm) errors.push(`${name} ${w} ${cs}: Merge enabled is ${ready}`);
      }
      const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      if (over > 0) errors.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
      await page.screenshot({ path: `${OUT}merge-${name}-${w}-${cs}.png` });
    }
  } finally {
    await page.context().unroute('**/api/v1/**', routeApi);
    page.off('pageerror', onError);
  }
  return errors.length ? [...new Set(errors)].join('\n') : 'ok: ' + (Object.keys(STATES).length + 1) + ' states';
};
