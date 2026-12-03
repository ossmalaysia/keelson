const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = 'function fieldInput(' + html.split('function fieldInput(')[1].split('\nfunction ')[0];
function input(value, record, people) {
  const context = vm.createContext({
    people, me: {actor: 'alice'}, lazyOptions() {},
    pick(blank, options, chosen) {
      return {value: options.some(([v]) => v === chosen) ? chosen : ''};
    },
  });
  vm.runInContext(source, context);
  return context.fieldInput('owner', {type: 'user', default: 'current_user'}, value, record).i.value;
}
test('editing preserves the literal current_user with unloaded or loaded people', () => {
  for (const people of [null, [], ['alice'], ['current_user']]) {
    assert.equal(input('current_user', {id: 'existing'}, people), 'current_user');
  }
});
test('only new-record defaults resolve current_user', () => {
  assert.equal(input('current_user', null, null), 'alice');
  assert.equal(input(null, null, ['alice']), 'alice');
  assert.equal(input(null, {id: 'existing'}, null), '');
});
