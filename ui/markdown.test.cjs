// The Markdown field parses without a browser. Run: node --test ui/markdown.test.cjs
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = 'function mdHref(' + html.split('function mdHref(')[1].split('\n// HTML shown as it renders')[0];
const context = vm.createContext({});
vm.runInContext(source, context);
const {mdParse, mdText, mdRender, markdownView, markdownInput} = context;
const plain = v => JSON.parse(JSON.stringify(v));
const parse = text => plain(mdParse(text));
const text = text => mdText(mdParse(text));

class Element {
  constructor(tag) { this.tagName = tag.toUpperCase(); this.children = []; this.attrs = {}; }
  append(...children) { this.children.push(...children); }
  prepend(child) { this.children.unshift(child); }
  replaceChildren(...children) { this.children = children; }
  setAttribute(name, value) { this.attrs[name] = String(value); }
  get firstElementChild() { return this.children.find(child => child instanceof Element); }
  get textContent() { return this.children.map(child => child.textContent).join(''); }
}
context.document = {createElement: tag => new Element(tag), createTextNode: textContent => ({textContent})};
const render = text => mdRender(mdParse(text));
const find = (root, tag) => (root.tagName === tag.toUpperCase() ? [root] : [])
  .concat((root.children || []).flatMap(e => find(e, tag)));

test('headings, paragraphs, line breaks, rules and page outline', () => {
  const input = Array.from({length: 6}, (_, i) => '#'.repeat(i + 1) + ' Checkpoint').join('\n')
    + '\r\nFirst line\rSecond line\n\n---\n\nNext paragraph';
  const blocks = parse(input);
  assert.deepEqual(blocks.slice(0, 6).map(b => b.level), [1, 2, 3, 4, 5, 6]);
  assert.deepEqual(blocks.slice(6).map(b => b.type), ['paragraph', 'rule', 'paragraph']);
  assert.deepEqual(blocks[6].children.map(n => n.type), ['text', 'break', 'text']);
  assert.deepEqual(render(input).children.map(e => e.tagName), ['H3', 'H4', 'H5', 'H6', 'H6', 'H6', 'P', 'HR', 'P']);
  assert.equal(find(render(input), 'br').length, 1);
  assert.equal(text(input), 'Checkpoint Checkpoint Checkpoint Checkpoint Checkpoint Checkpoint First line Second line Next paragraph');
});

test('lists preserve start numbers, blank lines between items and task marks', () => {
  const input = '# Continue\n6. Reopen gate\n\n7. Check lever\n\n+ [ ] Reset\n* [x] Log\n- Complete\n\n3) Recount';
  const blocks = parse(input);
  assert.deepEqual(blocks.slice(1).map(b => [b.start, b.items.length]), [[6, 2], [null, 3], [3, 1]]);
  assert.deepEqual(blocks[2].items.map(b => b.task), [false, true, null]);
  const dom = render(input);
  assert.deepEqual(find(dom, 'ol').map(e => e.attrs.start), ['6', '3']);
  assert.deepEqual(find(dom, 'ul')[0].children.map(e => e.textContent), ['☐ Reset', '☑ Log', 'Complete']);
  assert.equal(find(dom, 'input').length, 0);
  assert.equal(text(input), 'Continue Reopen gate Check lever Reset Log Complete Recount');
});

test('2, 3 and 4 spaces nest lists and indented lines stay with their item', () => {
  for (const width of [2, 3, 4]) {
    const pad = ' '.repeat(width);
    const input = ['- Open panel', pad + 'Watch the dial', pad + '6) Check relay',
      pad.repeat(2) + 'Wait one beat', pad.repeat(2) + '* Note reading', pad + '7) Record',
      '- Shut panel', '', 'Stop'].join('\n');
    const [list, paragraph] = parse(input);
    assert.equal(list.items.length, 2);
    const [intro, steps] = list.items[0].blocks;
    assert.deepEqual(intro.children.map(n => n.type), ['text', 'break', 'text']);
    assert.equal(steps.start, 6);
    assert.equal(steps.items.length, 2);
    assert.deepEqual(steps.items[0].blocks.map(b => b.type), ['paragraph', 'list']);
    assert.equal(paragraph.type, 'paragraph');
    assert.equal(text(input), 'Open panel Watch the dial Check relay Wait one beat Note reading Record Shut panel Stop');
  }
});

test('tables accept optional outer pipes, escaped pipes, and uneven rows', () => {
  const input = ['Stage | Reading | State | Note', '| :--- | ---: | :---: | --- |',
    'Valve\\|relay | **3** | Ready |', '| Fan | 4 | Idle | Skip | Extra |'].join('\n');
  const [table] = parse(input);
  assert.deepEqual(table.align, ['left', 'right', 'center', '']);
  assert.deepEqual(table.rows.map(r => r.length), [3, 4]);
  const dom = render(input), wrap = dom.children[0];
  assert.equal(wrap.className, 'md-table');
  assert.equal(wrap.tabIndex, 0);
  assert.deepEqual(find(dom, 'th').map(e => [e.textContent, e.attrs['data-align'], e.scope]),
    [['Stage', 'left', 'col'], ['Reading', 'right', 'col'], ['State', 'center', 'col'], ['Note', undefined, 'col']]);
  assert.deepEqual(find(dom, 'td').map(e => e.textContent), ['Valve|relay', '3', 'Ready', '', 'Fan', '4', 'Idle', 'Skip']);
  assert.equal(text(input), 'Stage Reading State Note Valve|relay 3 Ready Fan 4 Idle Skip');
  assert.equal(parse('Intro\nOnly column\n| --- |\nEntry')[1].type, 'table');
  assert.equal(parse('Left | Right\n--- | nope')[0].type, 'paragraph');
  assert.equal(find(render('| Symbol |\n| --- |\n| `a\\|b` |'), 'code')[0].textContent, 'a|b');
});

test('quotes keep line breaks and render nested Markdown', () => {
  const input = '> # Warning\n> First line\n> Second line\n>\n> > **Inside**\n> > - Check latch';
  const dom = render(input);
  assert.equal(find(dom, 'blockquote').length, 2);
  assert.equal(find(dom, 'br').length, 1);
  assert.equal(find(dom, 'strong')[0].textContent, 'Inside');
  assert.equal(find(dom, 'li')[0].textContent, 'Check latch');
});

test('both fence styles keep literal code and an unclosed fence runs to the end', () => {
  const input = ['````txt', '```', '  **wait** <flag>', '````', '~~~', '- no list', '~~~', '', '```', '  end', '# still code'].join('\n');
  assert.deepEqual(parse(input).map(b => b.text), ['```\n  **wait** <flag>', '- no list', '  end\n# still code']);
  assert.equal(find(render(input), 'pre').length, 3);
  assert.equal(find(render(input), 'strong').length, 0);
});

test('inline formatting nests, escapes punctuation and keeps underscores inside words', () => {
  const input = 'A **bold and *slanted*** line with *another*, _tilted_, ~~old~~, drafted_for, and \\*escaped\\* \\[brackets\\]. '
    + '`**literal** [label](https://notes.example.test) <switch>` and ``one ` mark``';
  const dom = render(input);
  assert.deepEqual(find(dom, 'strong').map(e => e.textContent), ['bold and slanted']);
  assert.deepEqual(find(dom, 'em').map(e => e.textContent), ['slanted', 'another', 'tilted']);
  assert.equal(find(dom, 's')[0].textContent, 'old');
  assert.deepEqual(find(dom, 'code').map(e => e.textContent), ['**literal** [label](https://notes.example.test) <switch>', 'one ` mark']);
  assert.equal(find(dom, 'a').length, 0);
  assert.match(dom.textContent, /drafted_for, and \*escaped\* \[brackets\]/);
});

test('links open safely and bare URLs leave trailing punctuation behind', () => {
  const dom = render('[**Map**](HTTP://notes.example.test/map_(north)) '
    + '[Desk](mailto:desk@example.test) (https://notes.example.test/path(a)). '
    + 'https://notes.example.test/next, https://notes.example.test/end!');
  const as = find(dom, 'a');
  assert.deepEqual(as.map(a => a.attrs.href), ['HTTP://notes.example.test/map_(north)', 'mailto:desk@example.test',
    'https://notes.example.test/path(a)', 'https://notes.example.test/next', 'https://notes.example.test/end']);
  assert.ok(as.every(a => a.target === '_blank' && a.rel === 'noopener noreferrer'));
  assert.equal(find(as[0], 'strong')[0].textContent, 'Map');
  assert.match(dom.textContent, /path\(a\)\)\. https:\/\/notes\.example\.test\/next, https:\/\/notes\.example\.test\/end!$/);
});

test('unsafe and relative addresses leave only their labels', () => {
  const bad = ['javascript:alert(1)', 'JaVaScRiPt:alert(1)', 'data:text/html,<script>',
    'vbscript:call()', 'file:note', 'ftp://notes.example.test', 'tel:123',
    'java\tscript:call()', 'java\nscript:call()', 'java\u0000script:call()', '\u202Ehttps://notes.example.test',
    ' https://notes.example.test', 'https://notes.example.test/a b', 'https://notes.example.test/a\u0001b',
    '//notes.example.test', '/notes', 'notes', '#notes'];
  bad.forEach(href => {
    const dom = render('[Stop](' + href + ')');
    assert.equal(dom.textContent, 'Stop', href);
    assert.equal(find(dom, 'a').length, 0, href);
  });
});

test('HTML stays literal and image syntax creates text or a link', () => {
  const dom = render('<tenant> <script>alarm()</script> <img src="https://notes.example.test/flag"> '
    + '![Flag](https://notes.example.test/flag) ![Hidden](data:image/png;base64,abc)');
  assert.equal(dom.textContent, '<tenant> <script>alarm()</script> <img src="https://notes.example.test/flag"> Flag Hidden');
  for (const tag of ['tenant', 'script', 'img']) assert.equal(find(dom, tag).length, 0);
  assert.deepEqual(find(dom, 'a').map(a => a.textContent), ['Flag']);
});

test('read and edit switches retain the source and preview the current value', () => {
  context.ui = {
    el(tag, className, children, attrs = {}) {
      const e = new Element(tag);
      e.className = className;
      e.hidden = 'hidden' in attrs;
      e.append(...(typeof children === 'string' ? [{textContent: children}] : children));
      return e;
    },
    textarea({value}) { return Object.assign(new Element('textarea'), {value, hidden: false}); },
    segmented(options) { return options; },
  };
  const value = '**Relay ready**';
  const [viewMode, shown, source] = markdownView(value, 'Runbook notes').children;
  assert.equal(viewMode.label, 'How to show the text');
  assert.deepEqual(plain(viewMode.options), [['preview', 'Preview'], ['source', 'Source']]);
  assert.equal(viewMode.value, 'preview');
  assert.ok(!shown.hidden);
  assert.equal(shown.textContent, 'Relay ready');
  assert.equal(source.hidden, true);
  viewMode.onChange('source');
  assert.equal(shown.hidden, true);
  assert.equal(source.hidden, false);
  assert.equal(source.textContent, value);
  viewMode.onChange('preview');
  assert.equal(shown.hidden, false);
  assert.equal(source.hidden, true);

  const {i, control} = markdownInput({label: 'Runbook notes'}, value);
  const [mode, ta, preview] = control.el.children;
  assert.equal(i, ta);
  assert.equal(control.control, ta);
  assert.equal(mode.value, 'edit');
  assert.equal(preview.hidden, true);
  assert.equal(ta.value, value);
  ta.value = '*New reading*';
  mode.onChange('preview');
  assert.ok(ta.hidden && ta.readOnly);
  assert.equal(find(preview, 'em')[0].textContent, 'New reading');
  mode.onChange('edit');
  assert.ok(!ta.hidden && !ta.readOnly);
  assert.equal(ta.value, '*New reading*');
});

test('long unmatched runs and deeply nested input finish quickly', () => {
  const hostile = ['*', '[', '>', '`'].map(c => c.repeat(20_000));
  hostile.push('`a``b'.repeat(4_000), '[x](https://notes.example.test'.repeat(1_000),
    'https://notes.example.test/'.repeat(1_000) + '\u0001');
  for (const input of hostile) {
    const start = performance.now(), blocks = mdParse(input);
    assert.ok(blocks.length);
    const elapsed = performance.now() - start;
    assert.ok(elapsed < 500, `${elapsed} ms for ${input.length} characters`);
  }
  assert.equal(find(render('>'.repeat(20_000)), 'blockquote').length, 8);
  assert.equal(find(render(Array.from({length: 40}, (_, i) => '  '.repeat(i) + '- Step').join('\n')), 'ul').length, 8);
});
