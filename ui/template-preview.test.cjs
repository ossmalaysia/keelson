// Run with node --test ui/template-preview.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.slice(html.indexOf('function templateSources('), html.indexOf('// Build → Assets:'));

function node(tag, children = [], attrs = {}) {
  return {
    tag, attrs, children: [children].flat(), isConnected: true,
    classList: {add() {}},
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
    querySelector() { return this.children[0]; },
    setAttribute(key, value) { this.attrs[key] = value; },
    addEventListener(name, fn) { this[name] = fn; },
  };
}

function fixture(items, remembered, records = [{id: 'recent'}]) {
  const buttons = {}, pdfs = [], requests = [], chips = [], storage = new Map();
  const recordKey = 'keelson.template-preview.["reader","Pattern","Notice"]';
  if (remembered) storage.set(recordKey, remembered);
  let picker, selector;
  const context = vm.createContext({
    A: '/api/v1', URLSearchParams, encodeURIComponent, me: {actor: 'reader'}, labs: {},
    meta: {entities: {
      Pattern: {fields: {blueprint: {}}},
      Notice: {documents: {brief: {layout_from: {entity: 'Pattern', source: 'blueprint'}}}},
      Report: {documents: {brief: {layout_from: {entity: 'Pattern', source: 'private'}}}},
    }},
    sessionStorage: {getItem: k => storage.get(k), setItem: (k, v) => storage.set(k, v), removeItem: k => storage.delete(k)},
    async api(method, path) {
      requests.push([method, path]);
      if (path.startsWith('/documents?')) return {items};
      if (path.startsWith('/records/Notice/')) return {id: remembered, _labels: {Notice: {[remembered]: 'Earlier'}}};
      return {items: records, _labels: {Notice: {recent: 'Latest'}}};
    },
    viewPdf(url, name, host) { pdfs.push({url, name}); host.append(node('pdf')); },
    ui: {
      el: (tag, _, children, attrs) => node(tag, children, attrs),
      textarea: ({value}) => ({...node('textarea'), value}),
      card: () => node('card', [node('body')]),
      button: ({label, onClick}) => buttons[label] = {...node('button', label), onClick},
      busy: (_, fn) => fn(),
      chip: args => { chips.push(args); return node('chip', args.label); },
      toolbar: ({filters, actions}) => node('toolbar', [...filters, ...actions]),
      skeleton: () => node('skeleton'),
      banner: ({title, text}) => node('banner', [title || text]),
      field: ({label, control}) => ({el: node('field', [label, control.el || control.control])}),
      refPicker: args => { picker = args; return {el: node('combobox')}; },
      select: args => { selector = {args, control: node('select')}; return selector; },
    },
  });
  vm.runInContext(source, context);
  return {context, buttons, pdfs, requests, chips, storage, recordKey, get picker() { return picker; }, get selector() { return selector; }};
}

const doc = {entity: 'Notice', doc: 'brief', title: 'Notice', document_title: 'Brief', valid: true, errors: [], in_use: false};
const visibleText = el => typeof el === 'string' ? el : el?.hidden ? '' : [el?.textContent, ...(el?.children || [])].map(v =>
  typeof v === 'string' ? v : v ? visibleText(v) : '').join(' ');

test('template source requires a visible field and uses a non-wrapping read-only control', () => {
  const {context} = fixture([]);
  assert.deepEqual([...context.templateSources('Pattern')], ['blueprint']);
  const control = context.templateSource('layout: []', 'source-label');
  assert.equal(control.wrap, 'off');
  assert.equal(control.readOnly, true);
  assert.equal(control.attrs['aria-labelledby'], 'source-label');
});

test('document picker prefers in-use, then valid, and shows every validation error', async () => {
  const broken = {...doc, doc: 'broken', valid: false, errors: ['First problem', 'Second problem']};
  const used = {...doc, doc: 'used', in_use: true};
  const f = fixture([broken, doc, used]);
  assert.equal(f.context.preferredTemplateDocument([broken, doc]), doc);
  assert.equal(f.context.preferredTemplateDocument([broken]), broken);
  const preview = f.context.templatePreview('Pattern', {id: 'draft'}, []);
  await preview.load();
  assert.equal(f.selector.args.value, '["Notice","used"]');
  assert.match(visibleText(preview.card), /Preview record/);
  assert.equal(f.chips.at(-1).label, 'In use');
  assert.equal(f.chips.at(-1).dot, true);
  assert.equal(f.pdfs.length, 1);
  assert.equal(f.buttons['Compare with the one in use'].hidden, true);
  f.selector.control.value = '["Notice","broken"]';
  await f.selector.control.onchange();
  assert.equal(f.pdfs.length, 1);
  assert.match(visibleText(preview.card), /First problem.*Second problem/);
});

test('record search and comparison use the saved template id and restore the session choice', async () => {
  const f = fixture([doc], 'earlier');
  const input = {...node('textarea'), value: 'layout: []'};
  const preview = f.context.templatePreview('Pattern', {id: 'draft&1'}, [[input, input.value]]);
  await preview.load();
  assert.equal(f.picker.value, 'earlier');
  assert.equal(f.selector, undefined);
  assert.match(visibleText(preview.card), /Notice to preview/);
  assert.doesNotMatch(visibleText(preview.card), /Preview record|Brief/);
  assert.equal(f.picker.records[0].label, 'Earlier');
  await f.picker.searchRecords('latest');
  assert.ok(f.requests.some(([, path]) => path.includes('q=latest') && path.includes('sort=-created_at')));
  f.picker.onChange('recent');
  assert.equal(f.storage.get(f.recordKey), 'recent');
  input.value = 'unsaved text';
  input.input();
  assert.match(visibleText(preview.card), /Preview shows the saved text/);
  f.buttons['Compare with the one in use'].onClick();
  assert.deepEqual(f.pdfs.slice(-2).map(x => x.url), [
    '/api/v1/documents/Notice/recent/brief?format=pdf&template=draft%261',
    '/api/v1/documents/Notice/recent/brief?format=pdf&preview=1',
  ]);
  await f.buttons['Refresh preview'].onClick();
  assert.ok(f.requests.every(([method, path]) => method === 'GET' && !path.includes('unsaved')));
});

test('an answer that cannot be told (null) shows no use chip and no layout error, and still previews', async () => {
  const f = fixture([{...doc, in_use: null, valid: null}]);
  const preview = f.context.templatePreview('Pattern', {id: 'draft'}, []);
  await preview.load();
  assert.equal(f.chips.length, 0);
  assert.doesNotMatch(visibleText(preview.card), /Layout needs changes/);
  assert.equal(f.pdfs.length, 1);
});

test('the preview picker distinguishes an empty entity from a cleared selection', async () => {
  const empty = fixture([{...doc, title: 'Workshop notice'}], undefined, []);
  const preview = empty.context.templatePreview('Pattern', {id: 'draft'}, []);
  await preview.load();
  assert.equal(empty.picker.placeholder, 'Choose a record');
  assert.equal(empty.picker.value, '');
  assert.match(visibleText(preview.card), /No Workshop notice yet to preview\./);
  assert.equal(empty.pdfs.length, 0);
  assert.equal(empty.chips.at(-1).label, 'Not in use');
  assert.equal(empty.chips.at(-1).dot, true);

  const populated = fixture([doc]);
  const populatedPreview = populated.context.templatePreview('Pattern', {id: 'draft'}, []);
  await populatedPreview.load();
  populated.picker.onChange('');
  assert.match(visibleText(populatedPreview.card), /Choose a record to preview\./);
  assert.doesNotMatch(visibleText(populatedPreview.card), /yet to preview/);
});

test('the edit form treats blank values as empty and announces the fill hint only with a ref', () => {
  const start = html.indexOf('function hasFormValue(');
  const context = vm.createContext({});
  vm.runInContext(html.slice(start, html.indexOf('// The fields a move asks for', start)), context);
  for (const value of [undefined, null, '', '  ', []]) assert.equal(context.hasFormValue(value), false);
  for (const value of [false, 0, ['id'], 'text']) assert.equal(context.hasFormValue(value), true);

  const marker = {}, hint = {}, control = node('textarea');
  const field = {control, el: {querySelector: css => css === '.field-req' ? marker : hint}};
  context.showFillHint(field, 'f_message', true, true);
  assert.equal(control.required, false);
  assert.equal(control.attrs['aria-required'], 'false');
  assert.equal(control.attrs['aria-describedby'], 'f_message-hint f_message-err');
  assert.equal(marker.hidden, true);
  assert.equal(hint.hidden, false);
  context.showFillHint(field, 'f_message', false, true);
  assert.equal(control.required, true);
  assert.equal(control.attrs['aria-describedby'], 'f_message-err');
  assert.equal(marker.hidden, false);
  assert.equal(hint.hidden, true);

  context.showFillHint(field, 'f_message', true, false);
  assert.equal(control.required, true);
  assert.equal(control.attrs['aria-required'], 'true');
  assert.equal(marker.hidden, false);
  assert.equal(hint.hidden, false);
  assert.equal(control.attrs['aria-describedby'], 'f_message-hint f_message-err');

  const optional = node('input');
  context.showFillHint({control: optional, el: {querySelector: () => hint}}, 'f_subject', true, false);
  assert.equal(optional.required, undefined);
  assert.equal(optional.attrs['aria-required'], undefined);
  assert.equal(hint.hidden, false);
});
