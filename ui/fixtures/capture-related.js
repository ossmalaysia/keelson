// Paste into the Playwright MCP tool browser_run_code_unsafe with a Keelson server running.
// The API answers below are made up. No account is needed. The service worker is kept off and
// each screen is loaded fresh (an address that differs only after # would not reload the page).
// Writes related-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureRelated = async (page) => {
  const OUT = ''; // set to a folder of your own for the screenshots (it must exist)
  if (!OUT) throw new Error('Set OUT to a folder for the screenshots first');
  const BASE = 'http://127.0.0.1:18470/';
  const lists = { Account: { title: 'Account', label: 'name', list: ['name', 'city'],
    fields: { name: { type: 'text', title: 'Name' }, city: { type: 'text', title: 'City' }, contact: { type: 'ref', entity: 'Person', title: 'Contact' }, order: { type: 'ref', entity: 'Order', title: 'Order' } },
    related: {
      people: { title: 'People', entity: 'Person', via: 'account', sort: 'name', limit: 3, kind: 'list' },
      open: { title: 'Open orders', entity: 'Order', via: 'account', where: "status == 'OPEN'", sort: '-placed_on', limit: 5, kind: 'list' },
      story: { title: 'Story', limit: 4, kind: 'timeline', timeline: [
        { entity: 'Note', via: 'account', at: 'at', title: 'subject', text: 'kind', direction: 'direction' },
        { entity: 'Order', via: 'account', at: 'placed_on', title: 'number', text: 'status' }] },
    } },
    Person: { title: 'Person', label: 'name', list: ['name', 'email', 'account', 'role'], fields: { name: { type: 'text', title: 'Name' }, email: { type: 'text', title: 'Email' }, account: { type: 'ref', entity: 'Account', title: 'Account' }, role: { type: 'enum', title: 'Role' } },
      // `back` lists the page's own entity, so an expanded row must leave it out
      related: {
        orders: { title: 'Orders', entity: 'Order', via: 'buyer', limit: 3, kind: 'list' },
        back: { title: 'Accounts', entity: 'Account', via: 'contact', kind: 'list' },
        log: { title: 'Notes', limit: 3, kind: 'timeline', timeline: [{ entity: 'Note', via: 'person', at: 'at', title: 'subject', text: 'kind', direction: 'direction' }] },
      } },
    // Order's only section points back at Account, so an open order row gets no arrow
    Order: { title: 'Order', label: 'number', list: ['number', 'status', 'total'], fields: { number: { type: 'text', title: 'Number' }, status: { type: 'enum', title: 'Status' }, total: { type: 'money', title: 'Total' }, placed_on: { type: 'date', title: 'Placed on' }, account: { type: 'ref', entity: 'Account' }, buyer: { type: 'ref', entity: 'Person' } },
      related: { accounts: { title: 'Accounts', entity: 'Account', via: 'order', kind: 'list' } } },
    Note: { title: 'Note', label: 'subject', fields: { subject: { type: 'text', title: 'Subject' }, kind: { type: 'enum', title: 'Kind' }, direction: { type: 'enum', title: 'Direction' }, at: { type: 'datetime', title: 'When' }, account: { type: 'ref', entity: 'Account' }, person: { type: 'ref', entity: 'Person' } } } };
  const people = ['Ava Tan', 'Ben Lim', 'Chloe Ng'].map((name, i) => ({ id: 'p' + i, name, email: name.split(' ')[0].toLowerCase() + '@example.test', role: ['DECISION_MAKER', 'BILLING', 'OTHER'][i] }));
  const notes = (from, n) => Array.from({ length: n }, (_, i) => ({ entity: i % 3 ? 'Note' : 'Order', id: 'n' + (from + i), at: `2026-11-${String(28 - from - i).padStart(2, '0')}T0${i % 9}:30:00Z`,
    title: i % 3 ? ['Site visit: agreed the June plan', 'Call: asked about delivery dates', 'Quote sent for the second floor'][i % 3] : 'ORD-00' + (40 - from - i), text: i % 3 ? ['MEETING', 'PHONE', 'EMAIL'][i % 3] : 'OPEN', direction: i % 3 ? ['INBOUND', 'OUTBOUND'][i % 2] : null }));
  const personSections = [
    { name: 'orders', kind: 'list', items: [{ id: 'o2', number: 'ORD-0042', status: 'OPEN', total: 240, buyer: 'p0' }], total: 2 },
    { name: 'back', kind: 'list', items: [{ id: 'a1', name: 'Harbour Foods', city: 'Penang', contact: 'p0' }], total: 1 },
    { name: 'log', kind: 'timeline', items: notes(0, 5).filter(n => n.entity === 'Note'), total: 4, left_out: 0, next_cursor: 'p1' },
  ];
  const states = {
    full: { people: { items: people, total: 7 }, open: { items: [{ id: 'o1', number: 'ORD-0041', status: 'OPEN', total: 1820.5 }], total: 9 }, story: { items: notes(0, 4), total: 11, left_out: 0, next_cursor: 'c1' } },
    empty: { people: { items: [], total: 0 }, open: { items: [], total: 0 }, story: { items: [], total: 0, left_out: 0 } },
    failed: { people: { items: people.slice(0, 2), total: 2 }, open: { error: { code: 'too_many_records', message: 'This section matches more than 20,000 records, too many to show here.' } }, story: { items: notes(0, 2), total: 2, left_out: 0 } },
  };
  let state = 'full';
  const answers = {
    '/auth/state': { claimed: true, signed_in: true }, '/whoami': { actor: 'Dana Example', scope: 'owner', is_user: true, sees_all_data: true },
    '/meta': { app: { title: 'Northwind service' }, entities: lists }, '/views': { items: [] }, '/automations': { items: [] },
    '/inbox': { count: 0, items: [] }, '/notifications': { unread: 0, items: [] },
    '/records/Account/a1': { id: 'a1', version: 1, name: 'Harbour Foods', city: 'Penang' },
  };
  const errors = [];
  const onError = e => errors.push(String(e));
  page.on('pageerror', onError);
  const routeApi = async route => {
    const url = new URL(route.request().url()), path = url.pathname.slice('/api/v1'.length);
    const json = (value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
    if (path in answers) return json(answers[path]);
    if (path === '/records/Account/a1/related') return json({ entity: 'Account', id: 'a1', sections: Object.entries(states[state]).map(([name, s]) => ({ name, title: lists.Account.related[name].title, kind: lists.Account.related[name].kind, ...s })) });
    if (path === '/records/Account/a1/related/story') return json({ name: 'story', kind: 'timeline', items: notes(4, 4), next_cursor: url.searchParams.get('cursor') === 'c1' ? 'c2' : null });
    if (path === '/records/Person/p0/related') return json({ entity: 'Person', id: 'p0', sections: personSections });
    if (path === '/records/Person/p0/related/log') return json({ name: 'log', kind: 'timeline', items: notes(5, 2).filter(n => n.entity === 'Note'), next_cursor: null });
    errors.push('Missing fixture for ' + path);
    return json({ error: { message: 'No fixture for this request.' } }, 404);
  };
  await page.addInitScript(() => { try { if (navigator.serviceWorker) navigator.serviceWorker.register = () => new Promise(() => {}); } catch (e) {} });
  await page.goto('about:blank');
  await page.context().route('**/api/v1/**', routeApi);
  try {
    for (const [w, h] of [[390, 2400], [1280, 1800]]) for (const cs of ['light', 'dark']) {
      await page.setViewportSize({ width: w, height: h });
      await page.emulateMedia({ colorScheme: cs });
      for (const name of ['full', 'more', 'empty', 'failed', 'expanded']) {
        state = name === 'more' || name === 'expanded' ? 'full' : name;
        await page.goto('about:blank'); await page.goto(BASE + '#/Account/a1');
        await page.evaluate(() => document.documentElement.removeAttribute('data-theme'));
        await page.waitForFunction(() => document.querySelector('[data-related]') && !document.querySelector('[data-related] .skeleton'));
        if (name === 'more') { await page.getByRole('button', { name: 'Load more' }).click(); await page.waitForFunction(() => document.querySelectorAll('[data-related] .list-item').length >= 8); }
        if (name === 'expanded') {
          await page.getByRole('button', { name: 'Show related for Ava Tan', exact: true }).click();
          await page.waitForFunction(() => document.querySelector('tr.related-nested table') && !document.querySelector('tr.related-nested .skeleton'));
          const nested = page.locator('tr.related-nested');
          if (await nested.getByRole('heading', { name: 'Accounts', exact: true, includeHidden: true }).count()) errors.push(`Expanded ${w} ${cs}: Accounts is present`);
          if (await nested.getByRole('button', { name: /^Show related/, includeHidden: true }).count()) errors.push(`Expanded ${w} ${cs}: nested rows have expand buttons`);
          if (await page.getByRole('button', { name: /^Show related for ORD-/ }).count()) errors.push(`Expanded ${w} ${cs}: an order row has an arrow though its only section points back`);
        }
        const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
        if (over > 0) errors.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
        await page.screenshot({ path: `${OUT}related-${name}-${w}-${cs}.png`, fullPage: true });
      }
    }
  } finally {
    await page.context().unroute('**/api/v1/**', routeApi);
    page.off('pageerror', onError);
  }
  return errors.length ? errors.join('\n') : 'ok: 5 states';
}
