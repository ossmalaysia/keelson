// Run with: node --test ui/push-box.test.cjs
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.slice(html.indexOf('const keyBytes='), html.indexOf('\n// A phone: drag a row sideways'));
const payload = {endpoint: 'https://fcm.googleapis.com/test', keys: {p256dh: 'key', auth: 'auth'}};

async function pushCard(permission, {subscribed = false, failPost = false} = {}) {
  const document = {body: {}};
  function node(kind, props = {}, children = []) {
    return {kind, ...props, children,
      get disabled() {return this.inactive},
      set disabled(value) {this.inactive = value;if (value && document.activeElement === this) document.activeElement = document.body},
      append(...nodes) {this.children.push(...nodes)},
      replaceChildren(...nodes) {this.children = nodes},
      focus() {document.activeElement = this}};
  }
  const ui = {
    el: tag => node(tag), toolbar: () => node('toolbar'),
    card: ({body}) => node('card', {}, body),
    formError: el => ({clear() {el.error = ''}, set(error) {el.error = error}}),
    banner: ({action, ...props}) => node('banner', props, [action]),
    button: props => node('button', props),
    toggle: ({onChange, ...props}) => {
      const control = node('switch', {...props, onClick: () => onChange(!props.checked)});
      return node('toggle', {control}, [control]);
    }
  };
  const posts = [], subscriptions = [];
  const subscription = {...payload, toJSON: () => payload};
  let sub = subscribed ? subscription : null;
  const pushManager = {
    getSubscription: async () => sub,
    subscribe: async options => {subscriptions.push(options);return sub = subscription}
  };
  const context = vm.createContext({ui, document, $: node, atob,
    navigator: {userAgent: '', serviceWorker: {ready: Promise.resolve({pushManager})}},
    Notification: {permission, async requestPermission() {return this.permission = 'granted'}},
    window: {PushManager: {}, isSecureContext: true}, matchMedia: () => ({matches: false}),
    async api(method, path, body) {
      if (method === 'GET' && path === '/push/key') return {public_key: 'AQID'};
      assert.equal(method, 'POST');
      assert.equal(path, '/push/subscriptions');
      posts.push(body);
      if (failPost && posts.length === 1) throw new Error('Could not save this device');
    }
  });
  vm.runInContext(source, context);
  const card = await context.pushBox();
  const find = (kind, el = card) => el.kind === kind ? el : el.children.map(child => find(kind, child)).find(Boolean);
  return {document, find, posts, subscriptions};
}

test('granted permission without a subscription offers one Turn on action', async () => {
  const {document, find, posts, subscriptions} = await pushCard('granted');
  const prompt = find('banner'), turnOn = find('button');
  assert.equal(prompt.tone, 'warning');
  assert.equal(prompt.title, 'Pop-ups are not on for this device');
  assert.equal(turnOn.label, 'Turn on');
  assert.equal(find('switch'), undefined);
  turnOn.focus();
  await turnOn.onClick();
  assert.equal(subscriptions.length, 1);
  assert.equal(subscriptions[0].userVisibleOnly, true);
  assert.deepEqual(Array.from(subscriptions[0].applicationServerKey), [1, 2, 3]);
  assert.deepEqual(posts, [payload]);
  assert.equal(find('banner'), undefined);
  assert.equal(find('switch').checked, true);
  assert.equal(document.activeElement, find('switch'));
});

test('a subscribed device has a switch and no prompt', async () => {
  const {find} = await pushCard('granted', {subscribed: true});
  assert.equal(find('banner'), undefined);
  assert.equal(find('switch').label, 'Turn off on this device');
  assert.equal(find('button').label, 'Send a test notification');
});

test('default permission keeps the switch and shows no prompt', async () => {
  const {find, posts} = await pushCard('default');
  assert.equal(find('banner'), undefined);
  assert.equal(find('switch').label, 'Turn on notifications');
  assert.equal(find('switch').checked, false);
  await find('switch').onClick();
  assert.deepEqual(posts, [payload]);
  assert.equal(find('switch').checked, true);
});

test('denied permission shows how to allow notifications again', async () => {
  const {find} = await pushCard('denied');
  assert.match(find('p').textContent, /^Notifications are blocked for this app\./);
  assert.match(find('p').textContent, /site settings icon beside the address bar.*Notifications.*Allow, then reload/);
  assert.match(find('p').textContent, /installed app or phone.*device or browser notification settings/);
  assert.equal(find('switch'), undefined);
  assert.equal(find('banner'), undefined);
});

test('a failed turn-on shows an error and can retry saving the subscription', async () => {
  const {document, find, posts, subscriptions} = await pushCard('granted', {failPost: true});
  find('button').focus();
  await find('button').onClick();
  assert.equal(find('div').error, 'Could not save this device');
  assert.ok(find('banner'));
  assert.equal(find('switch'), undefined);
  const retry = find('button');
  assert.equal(retry.label, 'Turn on');
  assert.ok(!retry.disabled);
  assert.equal(document.activeElement, retry);
  await retry.onClick();
  assert.deepEqual(posts, [payload, payload]);
  assert.equal(subscriptions.length, 1);
  assert.equal(find('div').error, '');
  assert.equal(find('banner'), undefined);
});
