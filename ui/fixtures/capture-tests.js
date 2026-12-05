// Screenshot matrix for every state of Build > Tests (see docs/ui.md, "Changing it").
// It answers the test, automation and record calls of the page itself, with made-up data, so nothing
// real is read or kept. Paste into the Playwright MCP tool `browser_run_code_unsafe` with any Keelson
// server running whose contract has the entities Mail, Customer, Contact and Deal, signed in
// once as an owner (OWNER / PASSWORD below).
// States: empty, several, after-run (one failure opened), form (filled in, with its text and a check),
// trace (a trial of a rule), draft (a trial kept as a test case).
// Writes tests-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureTests = async (page) => {
  const OUT = ''; // set to a folder of your own for the screenshots (it must exist)
  if (!OUT) throw new Error('Set OUT to a folder for the screenshots first');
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
  // ---- made-up data
  const autos = [
    { name: 'file_mail', title: 'File a new mail on its customer', entity: 'Mail' },
    { name: 'file_form_mail', title: "Make a lead from a website form's mail", entity: 'Mail' },
    { name: 'form_mail_deal', title: "Open a deal for a website contact form's mail", entity: 'Mail' },
  ];
  const c = (name, notes, when, expect) => ({ name, notes, given: { Customer: [{ id: 'c1', name: 'Example Trading', customer_code: 'EXT' }], Contact: [{ id: 'p1', customer: 'c1', name: 'Dana', email: 'dana@example.test' }] }, when, expect });
  const create = (data, as) => ({ create: { entity: 'Mail', as, data } });
  const cases = [
    c("a mail from a known contact is filed to that contact's customer", null, create({ sender: 'Dana@Example.test', subject: 'Hello' }, 'connector'), { Mail: { customer: 'c1', contact: 'p1', filing: 'FILED' } }),
    c('a reply in a conversation that is already filed goes to the same customer', 'Even from someone we do not know.', create({ sender: 'zed@unknown.example', thread: 't1' }, 'connector'), { Mail: { customer: 'c1', filing: 'FILED' } }),
    c('a mail from a supplier is marked as not a customer', null, create({ sender: 'billing@supplier.example' }, 'connector'), { Mail: { filing: 'NOT_A_CUSTOMER' } }),
    c('the AI agent cannot change a field that comes from the mailbox', null, { update: { entity: 'Mail', id: 'm1', as: 'ai_agent', data: { subject: 'Changed' } } }, { refused: 'read_only' }),
    c('a mail domain must be written in lower case', null, { create: { entity: 'MailDomain', as: 'admin', data: { domain: 'Mixed.Example', kind: 'FREE_MAIL' } } }, { refused: 'invariant_failed', count: { MailDomain: 0 } }),
  ];
  const result = (cs, bad) => ({
    passed: cs.length - bad.length, failed: bad.length,
    results: cs.map(x => bad.includes(x.name)
      ? { name: x.name, passed: false, refused: null, failures: ["the Mail acted on: `filing` should be FILED, but is NOT_FILED", 'there should be 1 Customer records, but there are 0'], runs: [{ automation: 'file_mail', entity: 'Mail', record_id: 'mail-1', status: 'done', error: null }] }
      : { name: x.name, passed: true, refused: null, failures: [], runs: [{ automation: 'file_mail', entity: 'Mail', record_id: 'mail-1', status: 'done', error: null }] }),
  });
  const trace = {
    automation: 'file_mail', entity: 'Mail', record_id: 'm1', status: 'done', error: null, proposed: false,
    note: 'A dry run: nothing was saved, and nothing was sent.',
    steps: [
      { kind: 'let', name: 'from', expression: 'lower(trim(sender))', value: 'dana@example.test' },
      { kind: 'let', name: 'from_domain', expression: 'domain(sender)', value: 'example.test' },
      { kind: 'let', name: 'listed_as', expression: 'find(MailDomain, domain, from_domain).kind', value: null },
      { kind: 'if', expression: "listed_as != 'FORM_SERVICE'", value: true },
      { kind: 'step', step: 0, action: 'update', ran: false, if: 'customer == null && find(Mail, thread, thread).customer != null', value: false, why: 'its `if` is not true' },
      { kind: 'lookup', function: 'find', entity: 'Contact', field: 'email_key', value: 'dana@example.test', pick: 'customer', matched: ['p1'], found: 'c1' },
      { kind: 'step', step: 1, action: 'update', ran: true, why: 'its `if` is true' },
      { kind: 'write', step: 1, action: 'update', entity: 'Mail', id: 'm1', fields: { customer: 'c1', contact: 'p1', filing: 'FILED' } },
      { kind: 'end', status: 'done', note: null },
    ],
    would_then_run: [{ automation: 'form_mail_deal', entity: 'Mail', record_id: 'm1', trigger: 'changed' }],
  };
  const draft = {
    case: {
      name: 'file_mail on Mail mail-1 (from a trial)', notes: 'Made from a dry run on a real record; names, addresses, phone numbers and ids were replaced by made-up ones.',
      given: { Customer: [{ id: 'customer-1', name: 'Alder Works', customer_code: 'ALD' }], Contact: [{ id: 'contact-1', customer: 'customer-1', name: 'Ivy', email: 'ivy@alder-test.example' }], Mail: [{ id: 'mail-1', sender: 'ivy@alder-test.example', subject: 'Quote for Alder' }] },
      when: { run: { automation: 'file_mail', id: 'mail-1' } }, expect: { 'mail-1': { customer: 'customer-1', contact: 'contact-1', filing: 'FILED' } },
    },
    differences: ['on the real record it would create 1 records, in the draft 0'],
    replaced: { ids: 3, words: 5, addresses: 2, domains: 1 }, saved: false,
  };
  let listed = [], ran = null;
  const body = r => { try { return JSON.parse(r.request().postData() || '{}'); } catch (e) { return {}; } };
  await page.route('**/api/v1/**', async route => {
    const u = new URL(route.request().url()), p = u.pathname.replace('/api/v1', ''), m = route.request().method(), json = (b, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(b) });
    if (p === '/tests' && m === 'GET') return json({ version: 7, items: listed });
    if (p === '/tests/run') { const b = body(route); return json(b.case ? result([b.case], []) : ran || result(listed, [])); }
    if (p.startsWith('/tests/') && m === 'PUT') return json(body(route).case);
    if (p === '/automations' && m === 'GET') return json({ items: autos });
    if (p.endsWith('/try/case')) return json(draft);
    if (p.endsWith('/try')) return json(trace);
    if (p === '/records/Mail') return json({ items: [{ id: 'm1', label: 'Hello from Dana' }, { id: 'm2', label: 'Quote request' }], _labels: { Mail: { m1: 'Hello from Dana', m2: 'Quote request' } } });
    return route.continue();
  });
  const card = (t) => page.locator('section.card').filter({ has: page.getByRole('heading', { name: t }) });
  const STATES = {
    empty: async () => { listed = []; },
    several: async () => { listed = cases; },
    'after-run': async () => { listed = cases; ran = result(cases, [cases[1].name]); await page.getByRole('button', { name: 'Run all' }).click(); await wait(600); },
    form: async () => {
      listed = [];
      const f = card('New test case'), field = (i) => f.getByLabel('Field', { exact: true }).nth(i), val = (i) => f.getByLabel('Value', { exact: true }).nth(i), add = (i) => f.getByRole('button', { name: 'Add a field' }).nth(i);
      await f.getByLabel('Name').fill("a mail from a known contact is filed to that contact's customer");
      await f.getByLabel('Kind of record').nth(0).selectOption('Customer');
      await field(0).selectOption('name'); await val(0).fill('Example Trading');
      await add(0).click(); await field(1).selectOption('customer_code'); await val(1).fill('EXT');
      await f.getByRole('button', { name: 'Add a record that exists first' }).click();
      await f.getByLabel('Kind of record').nth(1).selectOption('Contact');
      await field(2).selectOption('customer'); await val(2).fill('r1');
      await add(1).click(); await field(3).selectOption('name'); await val(3).fill('Dana');
      await add(1).click(); await field(4).selectOption('email'); await val(4).fill('dana@example.test');
      await f.getByLabel('Kind of record').nth(2).selectOption('Mail');
      await f.getByLabel('Who does it').selectOption('connector');
      await field(5).selectOption('sender'); await val(5).fill('Dana@Example.test');
      await add(2).click(); await field(6).selectOption('subject'); await val(6).fill('Hello');
      await field(7).selectOption('customer'); await val(7).fill('r1');
      await add(3).click(); await field(8).selectOption('filing'); await val(8).selectOption('FILED');
      await f.getByRole('button', { name: 'Add a count' }).click();
      await f.getByLabel('Records of this kind').selectOption('Customer'); await f.getByLabel('Should number').fill('1');
      await f.getByText('As text', { exact: true }).click();
      await f.getByRole('button', { name: 'Check' }).click(); await wait(500);
    },
    trace: async () => {
      const t = card('Try a rule');
      await t.getByLabel('Rule').selectOption('file_mail'); await wait(200);
      const pick = t.getByLabel(/to try it on/); await pick.focus(); await wait(500);   // the choices load when it is focused
      await pick.selectOption('m1');
      await t.getByRole('button', { name: 'Try the rule' }).click(); await wait(600);
    },
    draft: async () => {
      await STATES.trace();
      await card('Try a rule').getByRole('button', { name: 'Save as a test case' }).click(); await wait(600);
    },
  };
  for (const [name, setup] of Object.entries(STATES)) for (const [w, h] of [[390, 844], [1280, 900]]) for (const cs of ['light', 'dark']) {
    ran = null; listed = [];
    await page.setViewportSize({ width: w, height: h }); await page.emulateMedia({ colorScheme: cs });
    await page.goto(BASE + '#/Settings'); await wait(300);
    if (name === 'several' || name === 'after-run') listed = cases;
    await page.goto(BASE + '#/Tests'); await wait(900);
    await setup(); await wait(300);
    const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    if (over > 0) log.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
    // the page scrolls inside its own frame, so the window is made as tall as the content for a whole-page picture
    const tall = await page.evaluate(() => document.getElementById('main').scrollHeight + 160);
    await page.setViewportSize({ width: w, height: Math.min(tall, 7000) }); await wait(300);
    await page.screenshot({ path: `${OUT}tests-${name}-${w}-${cs}.png` });
  }
  await page.unroute('**/api/v1/**');
  return log.length ? log.join('\n') : 'ok: ' + Object.keys(STATES).length + ' states';
}
