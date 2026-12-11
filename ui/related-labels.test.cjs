// Names in related lists without a browser. Run: node --test ui/related-labels.test.cjs
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = ['etitle', 'ftitle', 'fdef', 'lab', 'fmt', 'relatedSections'].map(name => {
  const start = `function ${name}(`;
  return start + html.split(start)[1].split('\nfunction ')[0];
}).join('\n');

function node() {
  return {isConnected: true, append() {}, replaceChildren() {}};
}

test('related sections merge labels before rendering ref cells and timeline titles', async () => {
  const secs = [
    ['unavailable', {title: 'Unavailable', kind: 'list', entity: 'Order', via: 'account'}],
    ['story', {title: 'Story', kind: 'timeline', timeline: [
      {entity: 'Order', via: 'account', at: 'placed_on', title: 'buyer'},
    ]}],
    ['orders', {title: 'Orders', kind: 'list', entity: 'Order', via: 'account'}],
  ];
  // the server's shape: each section carries its own _labels, the reply itself has none
  const reply = {
    entity: 'Account', id: 'a1', sections: [
      {
        name: 'unavailable', title: 'Unavailable', kind: 'list',
        error: {code: 'too_many_records', message: 'Too many records'},
      },
      {
        name: 'story', title: 'Story', kind: 'timeline', sources: ['Order'],
        items: [{entity: 'Order', id: 'o1', at: '2026-12-11', title: 'p1'}],
        total: 1, left_out: 0,
      },
      {
        name: 'orders', title: 'Orders', kind: 'list',
        entity: 'Order', via: 'account', sort: '-created_at',
        items: [{id: 'o1', account: 'a1', number: 'ORD-1', buyer: 'p1', placed_on: '2026-12-11'}],
        total: 1,
        _labels: {Account: {a1: 'Harbour Foods'}, Order: {o1: 'ORD-1'}, Person: {p1: 'Ava Tan'}},
      },
    ],
  };
  let buyerCell, timelineTitle, bannerText;
  const context = vm.createContext({
    meta: {entities: {Order: {
      list: ['number', 'buyer'],
      fields: {
        number: {type: 'text'},
        account: {type: 'ref', entity: 'Account'},
        buyer: {type: 'ref', entity: 'Person'},
        placed_on: {type: 'date'},
      },
    }}},
    labs: {},
    refs: {},
    day: value => value,
    async api(method, path) {
      assert.equal(method, 'GET');
      assert.equal(path, '/records/Account/a1/related');
      return reply;
    },
    ui: {
      el: node,
      skeleton: node,
      card: node,
      loadMore: node,
      banner({text}) {
        bannerText = text;
        return node();
      },
      listItem({title}) {
        timelineTitle = title;
        return node();
      },
      table({columns, rows, cell}) {
        buyerCell = cell(rows[0], columns.find(column => column.key === 'buyer'));
        return {el: node()};
      },
    },
  });
  vm.runInContext(source, context);

  const related = context.relatedSections('Account', 'a1', secs, false);
  assert.equal(await related.load(), true);
  assert.equal(buyerCell, 'Ava Tan');
  assert.equal(timelineTitle, 'Ava Tan');
  assert.equal(bannerText, 'Too many records');
});
