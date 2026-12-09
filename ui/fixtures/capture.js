// Screenshot matrix for the UI gallery (see docs/plans/ui-design-system.md, "Verification").
// Paste into the Playwright MCP tool `browser_run_code_unsafe` (or wrap for @playwright/test)
// with the gallery server running and signed in once (OWNER / PASSWORD below).
// Writes <component>-<390|1440>-<light|dark>.png into OUT.
async (page) => {
  const OUT = '/tmp/keelson-ds/';               // change me; must exist
  const BASE = 'http://127.0.0.1:18470/';
  const OWNER = 'owner', PASSWORD = 'paste the password `keelson user add` printed';
  const log = [];
  const wait = (ms) => page.waitForTimeout(ms || 500);
  page.on('dialog', d => { log.push('native ' + d.type() + ': ' + d.message()); d.dismiss(); });
  await page.goto(BASE); await wait(800);
  if (await page.$('#si input[autocomplete=username]')) {
    await page.fill('#si input[autocomplete=username]', OWNER); await page.fill('#si input[type=password]', PASSWORD);
    await page.click('#si button[type=submit]'); await wait(1000);
  }
  // one notification for the bell and the Notifications page (import makes none)
  await page.evaluate(async () => { const g = await (await fetch('/api/v1/records/Request/r-7')).json();
    if (g.status === 'Draft') await fetch('/api/v1/records/Request/r-7', { method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ status: 'Submitted', version: g.version }) }); });
  // One proposed change (Changes page: details open after the report loads) and one API key (Settings: keys table).
  await page.evaluate(async () => {
    const ch = await (await fetch('/api/v1/changes?limit=25&offset=0')).json();
    if (!ch.items.some(c => c.status === 'proposed')) { const c = await (await fetch('/api/v1/contract')).json();
      await fetch('/api/v1/changes', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ summary: 'Gallery: retitle the app', contract: c.contract.replace('title: UI Gallery', 'title: UI Gallery (proposed)') }) }); }
    const ks = await (await fetch('/api/v1/keys')).json();
    if (!ks.items.length) await fetch('/api/v1/keys', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ name: 'gallery-key', scope: 'use', roles: [] }) });
  });
  for (const [w, h] of [[390, 844], [1440, 900]]) for (const cs of ['light', 'dark']) {
    const phone = w < 769, sfx = `${w}-${cs}`;
    await page.setViewportSize({ width: w, height: h }); await page.emulateMedia({ colorScheme: cs });
    const go = async (hash) => { await page.goto(BASE + hash); await page.reload(); await wait(900); };
    // #main is the scroller (body is 100dvh), so a full-page shot first lets the page grow; test-only CSS, never in index.html
    const shot = async (name, full) => {
      const tag = full ? await page.addStyleTag({ content: 'html,body{height:auto!important;overflow:visible!important}#main{overflow:visible!important;flex:none!important}' }) : null;
      await page.screenshot({ path: OUT + `${name}-${sfx}.png`, fullPage: !!full });
      if (tag) await tag.evaluate(t => t.remove()); };
    // a record action: its button in the action bar, or (phones) under More
    const act = async (label) => { const b = page.locator('.action-bar button:visible', { hasText: label }).first();
      if (await b.count()) return b.click();
      await page.getByRole('button', { name: 'More' }).click(); await wait(300);
      await page.locator('.menu-item', { hasText: label }).first().click(); };
    const safe = async (name, fn) => { try { await fn(); } catch (e) { log.push(name + ' ' + sfx + ' FAIL ' + e.message.split('\n')[0]); } };
    await safe('list', async () => { await go('#/Sample'); await shot('list-sample', true); });
    await safe('list-filtered', async () => { await go('#/Sample?kind=Beta&q=Sample'); await shot('list-filtered'); });
    await safe('list-page2', async () => { await go('#/Sample?offset=10'); await shot('list-pager'); });
    await safe('empty', async () => { await go('#/Empty'); await shot('empty-state'); });
    await safe('nomatch', async () => { await go('#/Sample?q=zzzz'); await shot('empty-nomatch'); });
    await safe('requests', async () => { await go('#/Request'); await shot('list-request-chips', true); });
    await safe('category', async () => { await go('#/Category'); await shot('list-category'); });
    if (phone) {
      await safe('sheet', async () => { await go('#/Sample'); await page.click('.fbtn'); await wait(); await shot('filter-sheet'); });
      await safe('drawer', async () => { await go('#/Sample'); await page.click('#burger'); await wait(); await shot('nav-drawer'); });
    } else {
      await safe('rail', async () => { await go('#/Sample'); await page.click('.cbtn'); await wait(); await shot('nav-rail'); await page.click('.cbtn'); await wait(); });
    }
    await safe('read', async () => { await go('#/Sample/s-01'); await shot('record-read', true); });
    await safe('read-sparse', async () => { await go('#/Sample/s-02'); await shot('record-read-sparse', true); });
    await safe('edit', async () => { await go('#/Sample/s-01'); await page.getByRole('button',{name:'Edit',exact:true}).first().click(); await wait(); await shot('form-edit', true); });
    await safe('new-errors', async () => { await go('#/Sample/new'); await page.locator('#main button:visible',{hasText:/^(Create|Save)$/}).first().click(); await wait(); await shot('form-new-errors', true); });
    await safe('focus', async () => { await go('#/Sample/new'); await page.keyboard.press('Tab'); await page.focus('#f_name'); await wait(200); await shot('focus-input'); });
    await safe('explain', async () => { await go('#/Sample/s-01');
      if (phone) { await page.getByRole('button',{name:'More'}).click(); await wait(300); await shot('more-menu'); await go('#/Sample/s-01'); }
      await act('Explain');
      await wait(); await shot('explain', true); });
    await safe('req-draft', async () => { await go('#/Request/r-1'); await shot('record-lifecycle-draft', true); });
    await safe('req-locked', async () => { await go('#/Request/r-2'); await shot('record-locked-waiting', true); });
    await safe('req-terminal', async () => { await go('#/Request/r-4'); await shot('record-locked-terminal', true); });
    await safe('inputs', async () => { await go('#/Request/r-2'); await act('Reject'); await wait(); await page.getByRole('dialog').getByRole('button',{name:'Reject'}).click(); await wait(800); await shot('dialog-inputs'); });
    await safe('line', async () => { await go('#/Request/r-1'); await page.locator(phone ? '.card .list-item' : '.card tbody tr').first().click(); await wait(); await shot('dialog-line'); });
    await safe('docs', async () => { await go('#/Request/r-1'); await act('Documents'); await wait();
      const open = page.locator('#main a:has-text("Open")').first(); await open.scrollIntoViewIfNeeded(); await shot('documents-box');
      await open.click(); await wait(1200); await shot('documents-viewer'); });
    await safe('approvals', async () => { await go('#/Approvals'); await shot('approvals', true); });
    await safe('notifs', async () => { await go('#/Notifications'); await shot('notifications', true); });
    await safe('palette', async () => { await go('#/Sample'); await page.keyboard.press('/'); await wait(200); await page.keyboard.type('Sam'); await wait(900); await shot('search-palette'); });
    for (const p of ['Settings', 'Remote', 'Contract', 'Assets', 'Connect', 'Audit'])
      await safe(p, async () => { await go('#/' + p); await shot('page-' + p.toLowerCase(), true); });
    await safe('Changes', async () => { await go('#/Changes');
      await page.getByRole('button', { name: 'Approve and apply' }).first().waitFor(); await shot('page-changes', true); });
    // the one-time key warning ("Copy this key now") only shows right after creating a key in the page
    await safe('key-created', async () => { await go('#/Settings'); await page.fill('input[placeholder^="Key name"]', `k-${w}-${cs}-${Date.now()}`);
      await page.click('button:has-text("Create key")'); await wait(800);
      await page.locator('text=Copy this key now').scrollIntoViewIfNeeded(); await shot('page-settings-key-created'); });
    await safe('banners', async () => { await go('#/Sample'); await page.evaluate(() => { ui.appBanner('off', offlineBanner); ui.appBanner('update-bar', updateBanner()); ui.toast('Saved'); }); await wait(300); await shot('banners-offline-update-toast'); });
  }
  return log; // after migration: must be [] (no native dialogs, no failed steps)
}
