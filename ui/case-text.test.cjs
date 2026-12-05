// The Tests page writes and reads a case as text without a library. Run: node --test ui/case-text.test.cjs
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = 'function caseText(' + html.split('function caseText(')[1].split('\n// Build > Tests: a case, and the trace')[0];
const context = vm.createContext({});
vm.runInContext(source, context);
const {caseText, caseRead} = context;
const plain = v => JSON.parse(JSON.stringify(v));

test('a case in the shapes the docs use is read as the same data', () => {
  const text = [
    '# a note', '- name: a mail from a known contact is filed', '  clock: 2026-12-04T09:00:00+08:00',
    '  given:', '    Customer: [{ id: c1, name: Example Trading, customer_code: EXT }]',
    '    Contact:  [{ id: p1, customer: c1, name: Dana, email: dana@example.test }]',
    '  when:', '    create:', '      entity: Mail', '      as: connector', '      data:', '        sender: Dana@Example.test',
    '        body: |', '          Name', '          Dana Example', '          Phone', '          +60 12-000 0000',
    '  expect:', '    Mail: { customer: c1, filing: FILED, note: "a: b, c", deal: null }', '    count: { Customer: 1 }', ''].join('\n');
  const [c] = plain(caseRead(text));
  assert.equal(c.name, 'a mail from a known contact is filed');
  assert.equal(c.clock, '2026-12-04T09:00:00+08:00');
  assert.deepEqual(c.given.Customer, [{id: 'c1', name: 'Example Trading', customer_code: 'EXT'}]);
  assert.equal(c.when.create.data.body, 'Name\nDana Example\nPhone\n+60 12-000 0000\n');
  assert.deepEqual(c.expect, {Mail: {customer: 'c1', filing: 'FILED', note: 'a: b, c', deal: null}, count: {Customer: 1}});
});

test('writing a case and reading it back gives the same case', () => {
  const c = {name: 'a, "tricky": name', given: {Deal: [{id: 'r1', title: '100', amount: 100, open: true, note: null, empty: ''}]},
    when: {update: {entity: 'Deal', id: 'r1', as: {user: 'sam', roles: ['sales', 'boss']}, data: {note: 'two\nlines\n', phone: '+60 1'}}}, expect: {count: {Deal: 1}, refused: 'not_allowed'}};
  assert.deepEqual(plain(caseRead(caseText([c]))), [c]);
});

test('every case file in KEELSON_CASES_DIR (an app\'s tests folder) reads and writes back unchanged', () => {
  const dir = process.env.KEELSON_CASES_DIR;
  if (!dir || !fs.existsSync(dir)) return;
  for (const f of fs.readdirSync(dir).filter(f => f.endsWith('.yaml'))) {
    const cases = plain(caseRead(fs.readFileSync(`${dir}/${f}`, 'utf8')));
    assert.ok(cases.length && cases.every(c => c.name), f);
    assert.deepEqual(plain(caseRead(caseText(cases))), cases, f);
  }
});

test('text that is not a case says which line is wrong', () => {
  assert.throws(() => caseRead('- name: x\n  when: { create: { entity: Deal '), /Line 2/);
  assert.throws(() => caseRead('- name: x\n\twhen: y'), /Line 2: indent with spaces/);
  assert.throws(() => caseRead('- name: x\n  name: y'), /"name" appears twice/);
});
