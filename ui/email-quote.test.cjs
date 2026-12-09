const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = 'function splitQuoted(' + html.split('function splitQuoted(')[1].split('\nfunction emailCard(')[0];
const context = vm.createContext({});
vm.runInContext(source, context);
const split = html => Array.from(context.splitQuoted(html));

test('splits the reply at the quote divider', () => {
  assert.deepEqual(split('<div>Reply</div><div><hr>Earlier</div>'), [
    '<div>Reply</div>', '<div><hr>Earlier</div>',
  ]);
});

test('keeps HTML without a quote divider whole', () => {
  const html = '<div>Message</div><hr>';
  assert.deepEqual(split(html), [html, null]);
});

test('keeps the second divider and message in the quoted thread', () => {
  const quoted = '<div><hr>Earlier</div><div><hr>Oldest</div>';
  assert.deepEqual(split('<div>Reply</div>' + quoted), ['<div>Reply</div>', quoted]);
});
