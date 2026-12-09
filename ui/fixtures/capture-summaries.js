// Paste into Playwright MCP browser_run_code_unsafe. Use a running Keelson server.
// All API calls are faked; no account credentials or live records are needed.
// Create OUT inside this worktree first. Captures 5 states x 2 widths x 2 themes.
globalThis.captureSummaries = async (page) => {
  const BASE = 'http://127.0.0.1:18471/';
  const OUT = 'engine/ui/fixtures/summaries-captures/';
  const log = [], calls = [];
  let state = 'several';
  const views = [
    { name: 'pipeline', label: 'Pipeline by stage', description: 'Open deals, separated by currency.', on: 'Deal', date: null, group_by: ['status', 'currency'], measures: [{name:'value', of:'sum(amount)'}, {name:'deals', of:'count()'}, {name:'secret', of:'sum(secret)', hidden:true}] },
    { name: 'monthly', label: 'Won by month', description: 'Won deals by closing month.', on: 'Deal', date: 'closed_at', group_by: ['month(closed_at)', 'currency'], measures: [{name:'value', of:'sum(amount)'}] },
    { name: 'unpaid', label: 'Unpaid by customer', description: 'Unpaid invoices with customer labels.', on: 'Invoice', date: 'issued', group_by: ['customer', 'currency'], measures: [{name:'balance', of:'sum(amount)'}, {name:'invoices', of:'count()'}] },
  ];
  const rows = {
    pipeline: [{status:'OPEN',currency:'MYR',value:10000,deals:4}, {status:'WON',currency:'MYR',value:5000,deals:2}, {status:'OPEN',currency:'SGD',value:2000,deals:3}, {status:'WON',currency:'SGD',value:500,deals:1}],
    monthly: [{'month(closed_at)':'2026-11',currency:'MYR',value:5000}, {'month(closed_at)':'2026-12',currency:'MYR',value:1500}],
    unpaid: [{customer:'c1',customer_label:'Alder Works',currency:'MYR',balance:12000,balance_empty:3,invoices:6}, {customer:'123',customer_label:'Straits Studio',currency:'SGD',balance:2000,balance_empty:1,invoices:2}, {customer:null,currency:'MYR',balance:0,balance_empty:2,invoices:2}],
  };
  const meta = {app:{name:'Summaries fixture'},menu:[],entities:{
    Deal:{label:'{number} {title}',list:['number','title','customer','status','amount'],fields:{number:{type:'text',title:'Deal number'},title:{type:'text',title:'Title'},customer:{type:'ref',entity:'Customer',title:'Customer'},status:{type:'enum',values:['OPEN','WON']},currency:{type:'enum',values:['MYR','SGD']},amount:{type:'money',currency:'currency',title:'Estimated value'},closed_at:{type:'datetime'}}},
    Invoice:{fields:{customer:{type:'ref',entity:'Customer'},currency:{type:'enum',values:['MYR','SGD']},amount:{type:'money',currency:'currency'},issued:{type:'date'}}},
    Customer:{fields:{name:{type:'text'}}},
  }};
  page.on('dialog', d => { log.push('native dialog: '+d.message()); d.dismiss(); });
  page.on('pageerror', e => log.push('page error: '+e.message));
  const json = (r, body, status=200) => r.fulfill({status,contentType:'application/json',body:JSON.stringify(body)});
  await page.route('**/api/v1/**', async route => {
    const u = new URL(route.request().url()), p = u.pathname.replace('/api/v1','');
    calls.push(u);
    if (p === '/auth/state') return json(route,{dev:true});
    if (p === '/whoami') return json(route,{actor:'Reader',scope:'use',roles:[]});
    if (p === '/meta') return json(route,meta);
    if (p === '/views') return json(route,{items:views});
    if (p.startsWith('/views/')) {
      const v = views.find(v => v.name === p.split('/').pop());
      if (!v) return json(route,{error:{message:'Unknown view'}},404);
      if (!v.date && (u.searchParams.has('from') || u.searchParams.has('to'))) log.push('bounds sent to all-time view');
      if ([...u.searchParams.keys()].some(k=>k.startsWith('group.'))) {
        for (const g of v.group_by) {
          try { JSON.parse(u.searchParams.get('group.'+g)); } catch { log.push('untyped group: '+g); }
        }
        return json(route,{records:Array.from({length:55},(_,i)=>'r'+(i+1)),truncated:true});
      }
      if (state === 'error' && v.name === 'pipeline') return json(route,{error:{code:'too_many_records',message:'this view reads 21,000 records, more than 20,000: narrow it with from/to'}},422);
      const items = state === 'empty' ? [] : rows[v.name];
      return json(route,{...v,date:v.date?{field:v.date,from:u.searchParams.get('from'),to:u.searchParams.get('to')}:null,rows:items,records:state==='empty'?0:20,as_of:'2026-12-05T02:30:00Z',timezone:'+08:00',groups_total:state==='truncated'?120:items.length,truncated:state==='truncated'});
    }
    if (p.startsWith('/records/')) {
      const ids = (u.searchParams.get('id.in')||'').split(',');
      if (ids.length > 50 || u.searchParams.get('labels') !== '1') log.push('invalid label request');
      // reversed: the drill must put each page back in the summary's order
      const n=id=>Number(id.slice(1)),items=ids.map(id=>({id,number:'DEAL-2026-'+String(n(id)).padStart(4,'0'),title:'Fit-out phase '+n(id),customer:'c'+(n(id)%3),status:'OPEN',currency:n(id)%2?'MYR':'SGD',amount:1000*n(id)})).reverse();
      return json(route,{items,_labels:{[p.split('/').pop()]:Object.fromEntries(ids.map(id=>[id,'Deal '+id.slice(1)])),Customer:{c0:'Alder Works',c1:'Straits Studio',c2:'Kampung Kitchen Sdn Bhd'}}});
    }
    if (p === '/inbox') return json(route,{items:[],total:0,can:false});
    if (p === '/notifications') return json(route,{items:[],unread:0});
    return json(route,{items:[],total:0});
  });
  // a cached page from an earlier build would hide the change under test
  await page.goto(BASE);await page.evaluate(async()=>{for(const k of await caches.keys())await caches.delete(k);for(const r of await navigator.serviceWorker.getRegistrations())await r.unregister();});
  try {
    for (const name of ['several','empty','truncated','error','drill']) for (const width of [390,1280]) for (const theme of ['light','dark']) {
      state=name;calls.length=0;
      await page.setViewportSize({width,height:width===390?844:900});
      await page.emulateMedia({colorScheme:theme});
      await page.goto(BASE+'?capture='+name+width+theme+'#/Summaries?from=2026-11-01&to=2026-11-30');
      await page.evaluate(theme=>{localStorage.setItem('keelson.theme',theme);document.documentElement.dataset.theme=theme;},theme);
      await page.getByText('Unpaid by customer',{exact:true}).first().waitFor();
      await page.waitForFunction(()=>!document.querySelector('#main .skeleton'));
      if (name==='drill') {
        await page.locator('#main tbody a, #main .sum-list a').first().click();
        await page.getByText('MYR 1,000.00',{exact:true}).first().waitFor();
        await page.getByText('Showing the first 500 records.',{exact:true}).waitFor();
        const first=await page.locator('.dialog-body tbody tr, .sheet-body .list-item').first().textContent();
        if (!/MYR 1,000\.00/.test(first)) log.push('drill order: '+first);
        if (width===1280) {
          const heads=await page.locator('.dialog-body thead th').allTextContents();
          if (heads.join('|')!=='Deal number|Title|Customer|Estimated value') log.push('drill columns: '+heads.join('|'));
          if (!/MYR 1,000\.00/.test(first)||!/Straits Studio/.test(first)) log.push('drill cells: '+first);
          await page.waitForTimeout(500); // let the dialog finish opening
          if (await page.locator('.dialog-body .table-wrap').evaluate(e=>e.scrollWidth>e.clientWidth)) log.push('drill table scrolls sideways at '+width);
          await page.screenshot({path:`${OUT}summaries-drill1-${width}-${theme}.png`});
          await page.getByRole('button',{name:'Next'}).click();
          await page.getByText('Fit-out phase 21',{exact:true}).waitFor();
        }
        const batches=calls.filter(u=>u.pathname.includes('/records/')).map(u=>u.searchParams.get('id.in').split(',').length);
        if (batches.join(',') !== (width===1280?'20,20':'20')) log.push('page fetches: '+batches);
      }
      if (name==='several') {
        const shares=await page.locator('#main .card').first().locator('.table-bar').evaluateAll(es=>es.map(e=>e.style.getPropertyValue('--share')));
        if (shares.join(',')!=='100%,50%,100%,25%') log.push('currency bar shares: '+shares);
        const bad=await page.locator('#main tbody tr').evaluateAll(rs=>rs.some(r=>r.querySelectorAll('a:not([tabindex="-1"])').length!==1));
        if(bad)log.push('row Tab stops');
        // a phone shows one row per group under a heading per currency, totals added within it only
        if (width===390) {
          const heads=await page.locator('#main .card').first().locator('.sum-head').allTextContents();
          if (heads.join('|').replace(/\s/g,' ')!=='MYRMYR 15,000.00 · 6 deals|SGDSGD 2,500.00 · 4 deals') log.push('phone headings: '+heads.join('|'));
          if (await page.locator('#main tbody').count()) log.push('phone still shows a table');
          if (await page.locator('#main .sum-list li').evaluateAll(ls=>ls.some(l=>l.querySelectorAll('a').length!==1))) log.push('phone row Tab stops');
          if (await page.locator('#main .card').nth(2).getByText('No customer',{exact:true}).count()!==1) log.push('null group not named');
        }
      }
      const overflow=await page.evaluate(()=>document.documentElement.scrollWidth>document.documentElement.clientWidth);
      if(overflow)log.push(`${name} ${width} ${theme}: horizontal overflow`);
      if(calls.filter(u=>u.pathname==='/api/v1/views').length!==1)log.push('catalogue not called once');
      await page.screenshot({path:`${OUT}summaries-${name}-${width}-${theme}.png`,fullPage:true});
    }
  } finally { await page.unroute('**/api/v1/**'); }
  return log.length?log.join('\n'):'ok: 20 captures';
}
