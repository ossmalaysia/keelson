// Paste into the Playwright MCP tool browser_run_code_unsafe with a Keelson server running.
// The API answers below are made up. No account or mailbox is needed.
// Writes email-<state>-<390|1280>-<light|dark>.png into OUT.
globalThis.captureEmail = async (page) => {
  const OUT = ''; // set to a folder of your own for the screenshots (it must exist)
  if (!OUT) throw new Error('Set OUT to a folder for the screenshots first');
  const BASE = 'http://127.0.0.1:18470/';
  const entity = 'OutgoingMail';
  const from = 'sales@example.test', shared = 'billing@example.test', to = 'maya@example.test';
  const account = { name: 'Dana Example', address: from };
  const customerName = 'Juniper Works';
  const text = 'Hi Maya,\n\nI’ve attached the quotation for the June service visit. Let me know if you’d like us to hold a date.\n\nThanks,\nDana';
  const html = `<div style="font-family:Arial,Helvetica,sans-serif;font-size:14px;line-height:20px;color:#222222">${text.replaceAll('\n', '<br>')}</div>
<table cellpadding="0" cellspacing="0" style="font-family:Arial,Helvetica,sans-serif;margin-top:18px;color:#18212e"><tbody><tr>
<td style="padding-right:14px;border-right:3px solid #365e9c"><b>Northwind</b><br><span style="font-size:11px;color:#365e9c">FIELD SERVICE</span></td>
<td style="padding-left:14px"><b>Dana Example</b><br><span style="font-size:12px">Service coordinator</span><br><a href="mailto:${from}" style="color:#365e9c;font-size:12px">${from}</a></td>
</tr></tbody></table>`;
  const draft = {
    from, from_name: account.name, to: [to], cc: ['service@example.test'],
    subject: 'Quotation for the June service visit', text, html,
    attachments: [{ name: 'Quotation Q-0148.pdf', mime: 'application/pdf', size: 218402 }],
    reply: false, problems: [], stage: 'Submitted', error: null, sent_at: null,
  };
  const emails = {
    ready: draft,
    problem: { ...draft, subject: 'Quotation for the July service visit', to: [], problems: ['At least one TO recipient is required'] },
    sent: { ...draft, subject: 'April service visit confirmed', stage: 'Sent', sent_at: '2026-12-05T04:34:00Z' },
    failed: { ...draft, subject: 'May service visit quotation', stage: 'Failed', error: 'The signed-in account cannot send as this mailbox.' },
    unknown: { ...draft, subject: 'October service visit quotation', stage: 'Unknown', error: 'Microsoft did not confirm whether the email was sent.' },
  };
  const labels = { ready: 'June service visit', problem: 'July service visit', sent: 'April service visit', failed: 'May service visit', unknown: 'October service visit' };
  const results = { sent: 'Sent', failed: 'Failed', unknown: 'Unknown' };
  const decisions = [
    { name: 'send', title: 'Approve and send', from: ['Submitted'], to: 'Sending', approval: true, allowed: true },
    { name: 'send_back', title: 'Send back', from: ['Submitted'], to: 'Draft', approval: true, allowed: true },
  ];
  const meta = { app: { title: 'Northwind service' }, entities: { [entity]: {
    title: 'Outgoing email', sends: true, send: { results }, label: '{title}', list: ['subject', 'stage'],
    can: { create: false, update: true, delete: false },
    fields: {
      title: { type: 'text', title: 'Name' }, subject: { type: 'text', title: 'Subject' }, stage: { type: 'enum', title: 'Stage' },
      created_at: { type: 'datetime', title: 'Created at' }, customer: { type: 'ref', entity: 'Customer', title: 'Customer' },
      contact: { type: 'ref', entity: 'Contact', title: 'To contact' },
    },
    lifecycle: { field: 'stage', initial: 'Draft', lock_states: ['Sending'], terminal: ['Sent'], lock_terminal: true, transitions: decisions },
  } } };
  const connector = {
    entity, connector: 'microsoft365.mail', syncs: false, connected: true, auth: 'signin', signin_ready: true,
    account, can_send_from: [from, shared], settings: { send_from: [from] }, mailboxes: [{ address: shared, kind: 'user' }],
  };
  const log = ['sent', 'failed', 'unknown', 'sent'].map((id, i) => ({
    when: ['2026-12-05T04:34:00Z', '2026-12-04T03:21:00Z', '2026-12-03T06:57:00Z', '2026-12-02T04:30:00Z'][i],
    record: id, label: labels[id], mailbox: i === 1 ? shared : from, recipients: { to: [to], cc: draft.cc },
    state: id, error: emails[id].error,
  }));
  const inbox = { count: 2, can_approve: true, _labels: { Customer: { juniper: customerName }, Contact: { maya: 'Maya Example' } }, items: ['ready', 'problem'].map(id => ({
    entity, id, label: labels[id], subject: emails[id].subject, state: 'Submitted', waiting_since: '2026-12-05T04:20:00Z',
    summary: { created_at: '2026-12-05T04:00:00Z', customer: 'juniper', ...(id === 'ready' ? { contact: 'maya' } : {}) },
    decisions: decisions.map(d => ({ ...d, field: 'stage', inputs: [] })),
  })) };
  const answers = {
    '/auth/state': { claimed: true, signed_in: true },
    '/whoami': { actor: 'Dana Example', scope: 'owner', is_user: true, sees_all_data: true },
    '/meta': meta, '/views': { items: [] }, '/automations': { items: [] },
    '/inbox': inbox, '/notifications': { unread: 0, items: [] },
    '/connectors': { available: true, connectors: [connector] },
    [`/connectors/${entity}/connect`]: { state: 'connected', account },
    [`/connectors/${entity}/mailboxes`]: { account, choices: [{ address: from, own: true, kind: 'user' }, { address: shared, kind: 'user' }] },
  };
  const errors = [];
  const onError = e => errors.push(String(e));
  page.on('pageerror', onError);
  const routeApi = async route => {
    const url = new URL(route.request().url()), path = url.pathname.slice('/api/v1'.length);
    const json = (value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
    if (path in answers) return json(answers[path]);
    if (path === `/connectors/${entity}/sends`) {
      return json(url.searchParams.get('offset') === '0' ? { items: log.slice(0, 3), next_offset: 3 } : { items: log.slice(3), next_offset: null });
    }
    if (path === `/connectors/${entity}/settings` && route.request().method() === 'PUT') {
      connector.settings.send_from = route.request().postDataJSON().send_from;
      return json(connector);
    }
    const match = /^\/records\/OutgoingMail\/([^/]+)(\/email)?$/.exec(path);
    if (match && emails[match[1]]) {
      const [, id, email] = match, { stage, subject } = emails[id];
      return json(email ? emails[id] : { id, version: 1, stage, subject, title: labels[id], _labels: { [entity]: labels } });
    }
    errors.push('Missing fixture for ' + path);
    return json({ error: { message: 'No fixture for this request.' } }, 404);
  };
  await page.route('**/api/v1/**', routeApi);
  try {
    for (const [w, h] of [[390, 844], [1280, 900]]) for (const cs of ['light', 'dark']) {
      await page.setViewportSize({ width: w, height: h });
      await page.emulateMedia({ colorScheme: cs });
      for (const [name, hash, ready] of [
        ...['ready', 'problem', 'sent', 'failed'].map(id => [id, `${entity}/${id}`, 'iframe[title="Email message"]']),
        ['approvals', 'Approvals', `a[href="#/${entity}/ready"]`],
        ['connectors', 'Connectors', 'button:has-text("Load more")'],
      ]) {
        await page.goto(BASE + '#/' + hash);
        await page.evaluate(() => document.documentElement.removeAttribute('data-theme'));
        await page.locator(ready).waitFor();
        if (ready.startsWith('iframe')) await page.frameLocator(ready).getByText('FIELD SERVICE').waitFor();
        if (name === 'approvals' && !await page.getByText(customerName, { exact: true }).first().isVisible()) errors.push(`${name} ${w} ${cs}: customer name is missing`);
        const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
        if (over > 0) errors.push(`${name} ${w} ${cs}: the page scrolls sideways by ${over}px`);
        await page.screenshot({ path: `${OUT}email-${name}-${w}-${cs}.png`, fullPage: true });
      }
    }
  } finally {
    await page.unroute('**/api/v1/**', routeApi);
    page.off('pageerror', onError);
  }
  return errors.length ? errors.join('\n') : 'ok: 6 states';
}
