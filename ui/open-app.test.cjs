// Run with node --test ui/open-app.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = [
  html.match(/^const ls=.*$/m)[0],
  html.slice(html.indexOf('const appDisplay='), html.indexOf('// The build this page was served with')),
  html.match(/^let installEvt=.*$/m)[0],
].join('\n');

function storage(values = {}) {
  return {getItem: key => values[key] ?? null, setItem: (key, value) => {values[key] = value}, removeItem: key => {delete values[key]}};
}

function boot({installed = true, standalone = false, launchQueue = true, signedIn = true, loaded = true,
  mobile = false, userAgent = '', local = storage(installed ? {'keelson.app': '1'} : {}), session = storage()} = {}) {
  const banners = new Map([['update-bar', {}]]), listeners = {}, timers = [];
  const context = vm.createContext({
    me: signedIn ? {actor: 'person'} : {}, meta: loaded ? {} : undefined, locked: false,
    window: launchQueue ? {launchQueue: {}} : {}, navigator: {userAgent, userAgentData: {mobile}},
    matchMedia: () => ({matches: standalone}), localStorage: local, sessionStorage: session,
    location: {href: 'https://example.test/#/first'},
    document: {getElementById: id => banners.get(id)},
    setTimeout: fn => timers.push(fn), addEventListener: (event, fn) => {listeners[event] = fn}, nav() {},
    ui: {button: opts => opts, appBanner: (id, opts) => opts ? banners.set(id, opts) : banners.delete(id)},
  });
  vm.runInContext(source, context);
  context.rememberAppWindow();
  return {context, local, session, listeners, timers, banners, banner: () => banners.get('open-app-bar')};
}

test('only eligible desktop tabs show the banner', () => {
  assert(boot().banner());
  for (const state of [{installed: false}, {standalone: true}, {launchQueue: false}, {signedIn: false},
    {loaded: false}, {mobile: true}, ...['Android', 'iPhone', 'iPad'].map(userAgent => ({userAgent}))]) {
    assert.equal(boot(state).banner(), undefined, JSON.stringify(state));
  }
});

test('opening the app records the flag and the install prompt clears it', () => {
  const app = boot({installed: false, standalone: true});
  assert.equal(app.local.getItem('keelson.app'), '1');
  assert.equal(app.banner(), undefined);
  const tab = boot({local: app.local});
  assert(tab.banner());
  tab.listeners.beforeinstallprompt({preventDefault() {}});
  assert.equal(app.local.getItem('keelson.app'), null);
  assert.equal(tab.banner(), undefined);
  assert(tab.banners.has('update-bar'));
});

test('the anchor refreshes its address before dismissal and dismissal survives a reload', () => {
  for (const [type, button] of [['click', 0], ['auxclick', 1]]) {
    const tab = boot(), {action} = tab.banner();
    tab.context.location.href = 'https://example.test/#/second';
    action['on'+type]({type, button});
    assert.equal(action.href, tab.context.location.href);
    assert(tab.banner());
    tab.timers.shift()();
    assert.equal(tab.banner(), undefined);
    assert.equal(boot({session: tab.session}).banner(), undefined);
  }
  assert(boot().banner());
});

test('blocked storage leaves startup and dismissal working', () => {
  const fail = () => {throw new Error('storage blocked')};
  const blocked = {getItem: fail, setItem: fail, removeItem: fail};
  assert.equal(boot({local: blocked}).banner(), undefined);
  assert.equal(boot({local: blocked, standalone: true}).banner(), undefined);
  boot({local: blocked}).listeners.beforeinstallprompt({preventDefault() {}});
  const tab = boot({session: blocked});
  tab.banner().onClose();
  tab.context.syncOpenAppBanner();
  assert.equal(tab.banner(), undefined);
});
