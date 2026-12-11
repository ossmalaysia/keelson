// Run with node --test ui/live.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.split('// live-helpers:start\n')[1].split('\n// live-helpers:end')[0];
const section=(start,end)=>html.slice(html.indexOf(start),html.indexOf(end,html.indexOf(start)));

const flush = () => new Promise(resolve => setImmediate(resolve));
function harness(globals={}){
  let now = 0, id = 0;
  const timers = new Map();
  const ctx = vm.createContext({
    AbortController,
    Date: {now: () => now},
    Math: Object.assign(Object.create(Math), {random: () => .5}),
    setTimeout(fn, delay){timers.set(++id, {at: now+delay, fn}); return id},
    clearTimeout(timer){timers.delete(timer)},
    ...globals,
  });
  vm.runInContext(source, ctx);
  vm.runInContext('Object.assign(globalThis,{liveDelay,livePollDelay})', ctx);
  return {
    ...ctx,
    run: code => vm.runInContext(code,ctx),
    async advance(ms){
      const until = now+ms;
      for(;;){
        const next = [...timers].sort((a,b) => a[1].at-b[1].at)[0];
        if(!next || next[1].at > until) break;
        const [id, timer] = next;
        timers.delete(id);
        now = timer.at;
        timer.fn();
        await flush();
      }
      now = until;
    },
  };
}

function transport(h){
  const streams = [], channels = new Set(), locks = new Map();
  class Source {
    constructor(url){this.url=url;this.events={};streams.push(this)}
    addEventListener(name, fn){this.events[name]=fn}
    emit(name, answer){this.events[name]({data:JSON.stringify(answer)})}
    close(){this.closed=true}
  }
  function channel(){
    const c={
      postMessage(data){
        for(const other of channels)if(other!==c)queueMicrotask(()=>other.onmessage({data}));
      },
      close(){channels.delete(c)},
    };
    channels.add(c);
    return c;
  }
  const webLocks={
    request(name, {signal}, fn){
      const previous=locks.get(name)||Promise.resolve();
      const task=previous.then(()=>{if(!signal.aborted)return fn()});
      locks.set(name,task);
      return task;
    },
  };
  function client(options={}){
    let revoked=0;
    const checks=[], answers=[], responses=[];
    const conn=h.liveConnection({
      person:'Alex',locks:webLocks,channel,Source,idle:()=>0,
      async get(query){
        checks.push(query);
        const response=responses.shift();
        if(response instanceof Error)throw response;
        return response||delta('one');
      },
      answer:(w,prev)=>answers.push([w,prev]),
      signedOut:()=>revoked++,
      ...options,
    });
    return {conn,checks,answers,responses,revoked:()=>revoked};
  }
  return {client,streams};
}
const delta=(cursor,props={})=>({cursor,reset:false,types:[],unread:0,contract_version:1,build:'screen',...props});

function appHarness(record={id:'mail-1',stage:'SENDING',version:1}){
  const banners=new Map(),overlays=[],reads=[],reopens=[];
  let workerUpdates=0,heldRead;
  const node=()=>({children:[],isConnected:true,append(){},after(){},replaceWith(){},replaceChildren(){},
    addEventListener(){},contains:()=>false,querySelector:()=>node(),querySelectorAll:()=>[]});
  const main={...node(),scrollLeft:0,scrollTop:0,replaceChildren(child){
    if(this.child)this.child.isConnected=false;
    this.child=child;this.scrollTop=0;
  }};
  const document={hidden:false,getElementById:id=>banners.get(id)?.el,addEventListener(){}};
  const paintBanner=(id,opts)=>{
    if(!opts)banners.delete(id);
    else banners.set(id,{...opts,el:{querySelector:()=>({textContent:opts.text}),closest:()=>null}});
  };
  const h=harness({
    document,main,overlays,window:{scrollX:0,scrollY:0},location:{hash:'#/Mail/mail-1'},
    navigator:{serviceWorker:{async getRegistration(){return {async update(){workerUpdates++}}}}},
    meta:{entities:{Mail:{sends:true,send:{on:'approve'},fields:{},
      lifecycle:{field:'stage',transitions:[{name:'approve',to:'SENDING'}]}}}},
    me:{contract_version:1},BUILD:'screen',cur:'Mail',lastHash:'#/Mail/mail-1',
    $:node,ttl:{},labs:{},listState:{},etitle:n=>n,humanEnum:s=>s,can:()=>false,jobTime:t=>t,
    ui:{el:node,chip:node,pageHeader:node,formError:node,button:opts=>opts,empty:node,banner:node,
      actionBar:node,toneFor:()=>'',appBanner:paintBanner},
    emailCard:()=>({card:node(),load(){}}),relatedCards:()=>null,listSequence:{invalidate(){}},
    async api(){return {...record}},
    async quietGet(url){reads.push(url);await heldRead;return {...record}},
    trackReopen:(...args)=>reopens.push(args),
    paintCount(){},pollJobs(){},seedInbox(){},liveDay(){},updateBanner:()=>({text:'Update available'}),
    inboxRefresh:{request(){},wake(){}},
  });
  h.run([
    'let screen, ftimer, dayTimer, unread=0, locked=false, liveSignedOut=false, dirty=false;',
    'const live={pause(){},resume(){}}; const liveVisible=()=>!document.hidden;',
    'function setInterval(fn,ms){const tick=()=>{fn();setTimeout(tick,ms)};setTimeout(tick,ms)}',
    section('function recordPath(', 'function crumbs('),
    section('function queuedEmailNotice(', '// The fields a move asks for'),
    section('function poll(){', "document.getElementById('bell').onclick"),
    section('function liveScreen(', 'function liveInteraction('),
    section('function keepView(', 'function liveDay('),
    section('let lastWorkerCheck=', 'async function startLive('),
    section('function liveVisibility(', 'for(const type of'),
    `const loadRecord=openRecord;
     openRecord=(...args)=>{trackReopen(...args);return loadRecord(...args)};`,
  ].join('\n'));
  return {...h,main,banners,overlays,reads,reopens,document,workerUpdates:()=>workerUpdates,
    open:()=>h.run("loadRecord('Mail','mail-1',true)"),setRecord:next=>{record={...record,...next}},
    holdRead(){let release;heldRead=new Promise(resolve=>{release=resolve});return release},
    hint:(types,props={})=>h.run(`liveAnswer(${JSON.stringify(delta('two',{types,...props}))},${JSON.stringify(delta('one'))})`),
  };
}

function listPageHarness(page){
  const document={};
  function el(tag,cls,content=[],attrs={}){
    const node={
      tagName:tag.toUpperCase(),dataset:{},children:[],parent:null,
      get textContent(){return this.children.map(c=>typeof c==='string'?c:c.textContent).join('')},
      get isConnected(){return this===document.body||!!this.parent?.isConnected},
      getAttribute:key=>attrs[key]??null,
      matches(selector){return selector.split(',').some(s=>{
        if(s==='[data-focus-item]')return 'focusItem' in this.dataset;
        if(s==='a[href]')return tag==='a'&&this.getAttribute('href')!==null;
        if(s==='[tabindex]')return this.getAttribute('tabindex')!==null;
        return s===tag;
      })},
      closest(selector){return this.matches(selector)?this:this.parent?.closest(selector)},
      querySelectorAll(selector){return this.children.flatMap(c=>typeof c==='string'?[]:[
        ...(c.matches(selector)?[c]:[]),...c.querySelectorAll(selector),
      ])},
      contains(other){return this===other||!!other?.parent&&this.contains(other.parent)},
      focus(){document.activeElement=this},
      addEventListener(){},
      append(...children){for(const c of children.flat(Infinity))if(c!=null){
        if(typeof c!=='string')c.parent=this;
        this.children.push(c);
      }},
      prepend(...children){const old=this.children.splice(0);this.append(...children,...old)},
      replaceChildren(...children){
        if(this.contains(document.activeElement)&&this!==document.activeElement)document.body.focus();
        for(const c of this.children)if(typeof c!=='string')c.parent=null;
        this.children=[];this.append(...children);
      },
    };
    node.append(content);return node;
  }
  const main=el('main'),dialogs=[];
  document.body=el('body','',main);document.body.focus();document.getElementById=()=>null;
  let items=[],refresh;
  const notices=url=>({items:url.includes('&read=1')?items:[],unread:0,read:items.length,more:false});
  const approvals=()=>({count:items.length,items});
  const button=({label,onClick})=>Object.assign(el('button','',label),{click:onClick});
  const h=harness({
    document,main,window:{scrollX:0,scrollY:0},$:tag=>el(tag),
    screen:{active:()=>true},meta:{entities:{Deal:{fields:{reason:{}}}}},labs:{},
    NEG:/reject/i,etitle:n=>n,humanEnum:s=>s,ago:()=>'',when:()=>'',
    liveVisible:()=>true,liveInteraction:()=>false,livePageReady:(p,fn)=>{refresh=fn},
    approvals,api:async(method,url)=>{assert.equal(method,'GET');return page==='Approvals'?approvals():notices(url)},
    quietGet:async url=>notices(url),paintCount(){},pushBox:async()=>el('div'),
    fieldInput:()=>({i:el('input')}),
    ui:{el,button,iconButton:({label,onClick})=>Object.assign(button({label:'',onClick}),{
      getAttribute:key=>key==='aria-label'?label:null,
    }),link:({href,label})=>el('a','',label,{href}),counter:()=>null,chip:()=>null,toneFor:()=>null,
      formError:()=>({clear(){}}),pageHeader:({actions})=>el('header','',actions),
      card:({title,body,footer})=>el('section','',[title,body,footer]),empty:()=>el('div'),
      field:({control})=>({el:control}),dialog:opts=>{dialogs.push(opts);return {result:Promise.resolve(null)}},
    },
  });
  h.run([
    'let unread=0; const inbox={can:true}; function setInbox(){}; const inboxRefresh={wake(){}};',
    'let approvalDeciding=false,approvalReading=0;',
    section('function keepView(', 'function livePageReady('),
    section('function askInputs(', '// The lines of a header'),
    section('async function approvalsPage(', '// Search and go to'),
    section('const swipeAt=', '// The Files page'),
  ].join('\n'));
  return {document,dialogs,
    buttons:label=>main.querySelectorAll('button').filter(b=>(b.getAttribute('aria-label')||b.textContent)===label),
    async open(rows){items=rows;if(page==='Approvals')await h.run('approvalsPage()');
      else{await h.run('notificationsPage()');await this.buttons('Show earlier')[0].click()}},
    async redraw(rows){items=rows;if(page==='Approvals')await h.run('approvalsPage(true,approvals())');else await refresh()},
  };
}

const deal=(id,inputs=[])=>({id,entity:'Deal',label:'Deal '+id,decisions:[{title:'Approve',inputs}]});
const notice=id=>({id,ids:[id,id+'-older'],title:'Same alert',url:'#/Deal/shared',read_at:1});
for(const [page,label,makeItem] of [
  ['Approvals','Approve',deal],
  ['Notifications','Clear Same alert',notice],
]){
  test(page+' drops focus when the focused item is removed',async()=>{
    const a=makeItem('A'),b=makeItem('B');
    for(const rows of [[a,b],[a]]){
      const h=listPageHarness(page);
      await h.open(rows);
      h.buttons(label)[0].focus();
      await h.redraw([b]);
      assert.notEqual(h.document.activeElement,h.buttons(label)[0]);
    }
  });

  test(page+' restores focus to the same item after it moves',async()=>{
    const h=listPageHarness(page),a=makeItem('A'),b=makeItem('B');
    await h.open([a,b]);
    h.buttons(label)[0].focus();
    const moved=a.ids?{...a,ids:[...a.ids].reverse()}:a;
    await h.redraw([b,moved]);
    assert.equal(h.document.activeElement,h.buttons(label)[1]);
  });

  test(page+' drops focus when the control is ambiguous before or after redraw',async()=>{
    const a=makeItem('A'),b=makeItem('B');
    for(const [before,after] of [[[a,a,b],[a,b]],[[a,b],[a,a,b]]]){
      const h=listPageHarness(page);
      await h.open(before);
      h.buttons(label)[0].focus();
      await h.redraw(after);
      assert.equal(h.document.activeElement,h.document.body);
    }
  });
}

test('an approval input dialog names the record',async()=>{
  const h=listPageHarness('Approvals');
  await h.open([deal('A',[{field:'reason'}])]);
  await h.buttons('Approve…')[0].click();
  assert.equal(h.dialogs[0].title,'Approve: Deal A');
});

test('the minute check reopens a queued email in place when its stage changes',async()=>{
  const h=appHarness();
  await h.open();
  h.main.scrollTop=120;
  h.setRecord({stage:'SENT'});
  await h.advance(59999);assert.equal(h.reads.length,0);
  await h.advance(1);
  assert.deepEqual(h.reopens,[['Mail','mail-1',true]]);
  assert.equal(h.main.scrollTop,120);
  assert.equal(h.banners.has('record-update'),false);
  h.hint(['Mail']);await flush();
  assert.equal(h.reopens.length,1);
});

test('a matching live hint refreshes a sending record within a second of the last check',async()=>{
  const h=appHarness({id:'mail-1',stage:'APPROVED',version:1,$sending:{stalled_since:1,queued_at:0}});
  await h.open();
  h.run('poll()');await flush();
  h.setRecord({stage:'SENT',$sending:undefined});
  h.hint(['Unrelated']);await flush();
  assert.equal(h.reads.length,1);
  h.hint(['Mail']);
  const release=h.holdRead();
  await h.advance(999);assert.equal(h.reads.length,1);
  await h.advance(1);assert.equal(h.reads.length,2);
  h.run('poll()');
  release();await flush();await h.advance(2000);
  assert.deepEqual(h.reopens,[['Mail','mail-1',true]]);
  assert.equal(h.reads.length,2);
  assert.equal(h.banners.has('record-update'),false);
});

test('editing, dirty forms, open dialogs and other record changes still offer Load latest',async()=>{
  for(const [setup,initial,stage] of [
    ["form({id:'mail-1',stage:'SENDING',version:1},'Mail',null,null,{edit:true})",'SENDING','SENT'],
    ['dirty=true','SENDING','SENT'],
    ['overlays.push({})','SENDING','SENT'],
    ['screen.line={active:()=>true,blocked:()=>false,read:()=>{}}','SENDING','SENT'],
    ['','SENDING','SENDING'],
    ['','DRAFT','SENDING'],
  ]){
    const h=appHarness({id:'mail-1',stage:initial,version:1});
    await h.open();await h.run(setup);
    h.setRecord({stage,version:2});
    h.hint(['Mail']);await flush();
    assert.deepEqual(h.reopens,[],setup||initial);
    assert.equal(h.banners.get('record-update')?.action?.label,'Load latest',setup||initial);
  }
});

test('session sign-in clears and suppresses the live sign-in banner until updates resume',async()=>{
  for(const bannerFirst of [false,true]){
    const banners=new Set(),node=()=>({children:[],value:'Alex',append(){},remove(){},replaceChildren(){},prepend(){}});
    let dialog,requests=0,stops=0,resumes=0;
    const h=harness({
      A:'/api/v1',meta:{},me:{actor:'Alex'},offlineBanner:{},$:node,
      document:{getElementById:id=>banners.has(id)},
      fetch:async()=>++requests===1?{status:401}:{ok:true,json:async()=>'saved'},
      post:async()=>({name:'Alex'}),live:{stop(){stops++}},liveVisibility(){resumes++},
      ui:{el:node,input:node,field:()=>({el:node()}),toolbar:node,button:node,card:node,busy:(button,fn)=>fn(),
        appBanner(id,opts){if(opts)banners.add(id);else banners.delete(id)},
        dialog(opts){dialog=opts;return {close(){dialog=null},pane:{querySelector:node}}},
      },
    });
    h.run([
      'let locked=false, signing=null, liveSignedOut=false;',
      section('function field(fm,', 'function setupAdmin('),
      section('async function api(', 'const main=document'),
      section('function showLiveSignIn(', 'async function quietGet('),
    ].join('\n'));
    if(bannerFirst){h.run('showLiveSignIn()');assert.equal(banners.has('live-signin'),true)}
    const request=h.run("api('PATCH','/records/Mail/mail-1',{})");
    await flush();
    assert.equal(stops,1);
    assert.equal(dialog.layer,'signin');
    assert.equal(banners.has('live-signin'),false);
    h.run('showLiveSignIn()');
    assert.equal(banners.has('live-signin'),false);
    await dialog.form.onsubmit({preventDefault(){}});
    assert.equal(await request,'saved');
    assert.equal(dialog,null);
    assert.equal(h.run('locked || liveSignedOut'),false);
    assert.equal(resumes,1);
    assert.equal(banners.has('live-signin'),false);
  }
});

test('the service worker checks once per newer build and throttles visible resumes',async()=>{
  const h=appHarness();
  h.hint([],{contract_version:2});await flush();
  assert.equal(h.workerUpdates(),0);
  h.document.hidden=true;
  h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),0);
  h.document.hidden=false;
  h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),1);
  h.hint([],{build:'next'});h.hint([],{build:'next'});await flush();
  assert.equal(h.workerUpdates(),2);
  h.hint([],{build:'later'});h.hint([],{build:'next'});await flush();
  assert.equal(h.workerUpdates(),3);
  await h.advance(179999);
  h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),3);
  await h.advance(1);
  h.run('liveVisibility()');h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),4);
});

test('page types include both link directions, parts, timelines, rollups and lookup sources',()=>{
  const {liveTypes}=harness();
  const entities={
    Invoice:{fields:{buyer:{type:'ref',entity:'Company'}},parts:[{entity:'Line'}],
      related:{activity:{timeline:[{entity:'Note'},{entity:'Call'}]}},
      computed:{paid:{rollup:{entity:'Payment'}},rate:{expr:"first('Rate', 'code', currency).value"}}},
    Line:{fields:{item:{type:'ref',entity:'Product'}}},Refund:{fields:{invoice:{type:'ref',entity:'Invoice'}}},
    Company:{},Note:{},Call:{},Payment:{},Rate:{},Product:{},Unrelated:{},
  };
  assert.deepEqual([...liveTypes(entities,['Invoice'])].sort(),
    ['Call','Company','Invoice','Line','Note','Payment','Product','Rate','Refund']);
  assert.deepEqual([...liveTypes(entities,['Unrelated','Product'])].sort(),['Line','Product','Unrelated']);
});

test('refreshes wait for interaction, run one at a time and keep one trailing refresh',async()=>{
  const h=harness(),starts=[];
  let release, ready=true;
  const queue=h.liveQueue(()=>{starts.push(true);return new Promise(resolve=>{release=resolve})},()=>3000,()=>ready);
  queue.request();queue.request();await flush();
  assert.equal(starts.length,1);
  await h.advance(3500);
  assert.equal(starts.length,1);
  ready=false;release();await flush();await h.advance(1000);
  assert.equal(starts.length,1);
  ready=true;queue.wake();await h.advance(250);
  assert.equal(starts.length,2);
  queue.request();release();await flush();await h.advance(2999);
  assert.equal(starts.length,2);
  await h.advance(1);
  assert.equal(starts.length,3);
});

test('a late result loses its sequence when the search or page changes',()=>{
  const h=harness();
  let active=true;
  const seq=h.liveSequence(()=>active);
  const search=seq.start();
  seq.invalidate();
  assert.equal(search(),false);
  const quiet=seq.start(), more=seq.start();
  assert.equal(quiet(),false);
  assert.equal(more(),true);
  active=false;
  assert.equal(more(),false);
});

test('visible tabs share the person’s stream and release it on hide or sign-out',async()=>{
  const {client,streams}=transport(harness());
  const a=client(),b=client(),c=client({person:'Sam'});
  for(const tab of [a,b,c])await tab.conn.resume();
  await flush();
  assert.equal(streams.length,2);
  b.conn.checkNow();await flush();
  assert.deepEqual(a.checks,['','?since=one']);
  streams[0].onopen();
  streams[0].emit('live',delta('two',{types:['Invoice']}));
  await flush();
  assert.equal(b.answers.at(-1)[0].cursor,'two');
  assert.equal(c.answers.at(-1)[0].cursor,'one');
  a.conn.pause();await flush();
  assert.equal(streams[0].closed,true);
  assert.equal(streams.length,3);
  assert.match(streams[2].url,/since=two$/);
  b.conn.stop();await flush();
  assert.equal(streams[2].closed,true);
  a.responses.push(delta('three',{reset:true}));
  await a.conn.resume();await flush();
  assert.equal(a.checks.at(-1),'?since=two');
  assert.equal(a.answers.at(-1)[0].reset,true);
  assert.match(streams[3].url,/since=three$/);
  a.conn.pause();c.conn.pause();
});

test('a missing EventSource polls at the active and idle rates and stops on hide',async()=>{
  const h=harness(),{client,streams}=transport(h);
  let idle=0;
  const a=client({Source:undefined,idle:()=>idle});
  await a.conn.resume();await flush();
  assert.equal(a.checks.length,1);
  await h.advance(2999);assert.equal(a.checks.length,1);
  idle=300000;
  await h.advance(1);assert.equal(a.checks.length,2);
  await h.advance(14999);assert.equal(a.checks.length,2);
  await h.advance(1);assert.equal(a.checks.length,3);
  a.conn.pause();await h.advance(60000);
  assert.equal(a.checks.length,3);
  assert.equal(streams.length,0);
});

test('socket errors close native reconnection and retry with growing waits',async()=>{
  const h=harness(),{client,streams}=transport(h);
  const a=client({locks:undefined});
  await a.conn.resume();
  for(const [i,status,delay] of [[0,429,2000],[1,501,4000]]){
    a.responses.push(Object.assign(new Error('stream unavailable'),{status}));
    const stream=streams[i];stream.onerror();await flush();
    assert.equal(stream.closed,true);
    await h.advance(delay-1);assert.equal(streams.length,i+1);
    await h.advance(1);assert.equal(streams.length,i+2);
  }
  streams[2].onopen();
  const reads=a.checks.length;
  await h.advance(12000);
  assert.equal(a.checks.length,reads);
  assert.equal(h.liveDelay(0,0),1600);
  assert.equal(h.liveDelay(0,1),2400);
  assert.equal(h.liveDelay(20,0),40000);
  assert.equal(h.liveDelay(20,1),60000);
  a.conn.pause();
});

test('a silent stream is checked at 40 seconds and falls back on a missed change',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client({channel:null});
  await a.conn.resume();streams[0].onopen();
  await h.advance(39999);assert.equal(a.checks.length,1);
  await h.advance(1);assert.equal(a.checks.length,2);
  await h.advance(59999);assert.equal(a.checks.length,2);
  a.responses.push(delta('missed',{types:['Invoice']}));
  await h.advance(1);
  assert.equal(a.checks.length,3);
  assert.equal(streams[0].closed,true);
  assert.equal(a.answers.at(-1)[0].cursor,'missed');
  await h.advance(2000);
  assert.match(streams[1].url,/since=missed$/);
  a.conn.pause();
});

test('a live answer overtaking a JSON check keeps its cursor and any missing types',async()=>{
  const h=harness(),{client,streams}=transport(h);
  let finish;
  const a=client({channel:null,get:query=>query?new Promise(resolve=>{finish=resolve}):Promise.resolve(delta('one'))});
  await a.conn.resume();streams[0].onopen();
  await h.advance(40000);
  streams[0].emit('live',delta('three',{types:['Invoice'],unread:3}));
  finish(delta('two',{types:['Payment'],unread:2}));await flush();
  assert.equal(streams[0].closed,true);
  assert.deepEqual([...a.answers.at(-1)[0].types],['Payment']);
  assert.equal(a.answers.at(-1)[0].cursor,'three');
  assert.equal(a.answers.at(-1)[0].unread,3);
  a.conn.pause();
});

test('end checks immediately, recovers a reset once, and stops quietly on 401',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client(),b=client();
  a.responses.push(delta('one',{reset:true}));
  await a.conn.resume();await b.conn.resume();
  assert.equal(a.checks[0],'');
  assert.match(streams[0].url,/since=one$/);
  a.responses.push(delta('restart',{reset:true}));
  streams[0].emit('end');await flush();
  assert.equal(a.checks.at(-1),'?since=one');
  assert.equal(b.answers.filter(([w])=>w.reset).length,1);
  await h.advance(2000);
  assert.match(streams[1].url,/since=restart$/);
  a.responses.push(Object.assign(new Error('unauthorized'),{signIn:true}));
  streams[1].emit('end');await flush();
  assert.equal(a.revoked(),1);
  assert.equal(b.revoked(),1);
  await a.conn.resume();await h.advance(60000);
  assert.equal(streams.length,2);
});
