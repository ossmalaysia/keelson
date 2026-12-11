// Calendar dates and colours without a browser. Run: node --test ui/calendar.test.cjs
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.split('// calendar-helpers:start\n')[1].split('\n// calendar-helpers:end')[0];
const context = vm.createContext({});
vm.runInContext(source, context);
const {calAdd, calValid, calRange, calDays, calByDay, calColourKey, calTone, calToday, calPeriod} = context;
const range = (...args) => ({...calRange(...args)});

test('month ranges over year end start on Monday and use at most six weeks', () => {
  assert.deepEqual(range('2026-12-31', 'month'), {from: '2026-11-30', to: '2027-01-03'});
  assert.deepEqual(range('2027-01-01', 'month'), {from: '2026-12-28', to: '2027-01-31'});
  const {from, to} = calRange('2026-08-01', 'month');
  assert.equal(from, '2026-07-27');
  assert.equal(to, '2026-09-06');
  assert.equal(calDays(from, to).length, 42);
  assert.equal(new Date(from + 'T00:00:00Z').getUTCDay(), 1);
});

test('February uses four weeks when it fits and includes leap day when present', () => {
  assert.deepEqual(range('2027-02-10', 'month'), {from: '2027-02-01', to: '2027-02-28'});
  assert.deepEqual(range('2028-02-29', 'month'), {from: '2028-01-31', to: '2028-03-05'});
  assert.deepEqual(range('2028-02-29', 'month', true), {from: '2028-02-01', to: '2028-02-29'});
  assert.equal(calValid('2028-02-29'), true);
  assert.equal(calValid('2027-02-29'), false);
  assert.equal(calAdd('2028-02-28', 2), '2028-03-01');
});

test('weeks run Monday to Sunday and have a readable period name', () => {
  const {from, to} = calRange('2026-12-13', 'week');
  assert.equal(from, '2026-12-07');
  assert.equal(to, '2026-12-13');
  assert.equal(calDays(from, to).length, 7);
  assert.equal(calPeriod(from, 'week', from, to), '7 – 13 Dec 2026');
  assert.equal(calPeriod(from, 'month', from, to), 'December 2026');
  assert.deepEqual(range('2027-01-01', 'week'), {from: '2026-12-28', to: '2027-01-03'});
  assert.equal(calPeriod('2027-01-01', 'week', '2026-12-28', '2027-01-03'), '28 Dec 2026 – 3 Jan 2027');
});

test('spanning records appear on both ends and every visible day between', () => {
  const rows = [
    {id: 'spans', day: '2026-12-30', end_day: '2027-01-02'},
    {id: 'one', day: '2027-01-01', end_day: null},
    {id: 'outside', day: '2027-01-04', end_day: '2027-01-05'},
  ];
  const days = calDays('2026-12-29', '2027-01-03');
  const byDay = calByDay(rows, days);
  const ids = day => Array.from(byDay.get(day), r => r.id);
  assert.deepEqual(ids('2026-12-29'), []);
  assert.deepEqual(ids('2026-12-30'), ['spans']);
  assert.deepEqual(ids('2026-12-31'), ['spans']);
  assert.deepEqual(ids('2027-01-01'), ['spans', 'one']);
  assert.deepEqual(ids('2027-01-02'), ['spans']);
  assert.deepEqual(ids('2027-01-03'), []);
  assert.deepEqual(Array.from(calByDay(rows, ['2027-01-02']).get('2027-01-02'), r => r.id), ['spans']);
});

test('catalogue indices select stable tones even when other values are filtered out', () => {
  const values = ['HELD', 'CONFIRMED', 'DRAFT', 'CANCELLED', 'WAITING', 'BOOKED', 'OPEN'];
  const indices = new Map(values.map((v, index) => [calColourKey('status', v), index]));
  indices.set(calColourKey('project.status', 'WAITING'), 7);
  assert.deepEqual(values.map(v => calTone(v, indices, 'status')), ['warning', 'success', 'info', 'neutral', 'violet', 'teal', 'warning']);
  const filtered = new Map([[calColourKey('status', 'WAITING'), 4]]);
  assert.equal(calTone('WAITING', filtered, 'status'), calTone('WAITING', indices, 'status'));
  assert.equal(calTone('WAITING', indices, 'project.status'), 'success');
  assert.equal(calTone(null, indices), 'neutral');
});

test('unknown values are hashed from their text', () => {
  assert.equal(calTone('ABC', new Map()), 'warning');
  assert.equal(calTone('ABC', new Map([[calColourKey('status', 'HELD'), 3]])), 'warning');
  assert.equal(calTone('ABD', new Map()), 'success');
});

test('today uses the workspace offset or time zone at the given instant', () => {
  const late = Date.parse('2026-12-31T18:00:00Z');
  assert.equal(calToday('+08:00', late), '2027-01-01');
  assert.equal(calToday('Asia/Kuala_Lumpur', late), '2027-01-01');
  assert.equal(calToday('-05:00', Date.parse('2027-01-01T02:00:00Z')), '2026-12-31');
  assert.equal(calToday('UTC', late), '2026-12-31');
});

test('a date field defaults to the same workspace day as the calendar', () => {
  const now = Date.parse('2026-12-31T18:00:00Z');
  class FixedDate extends Date {
    static now() { return now; }
  }
  const forms = vm.createContext({
    Date: FixedDate,
    meta: {app: {timezone: '+08:00'}},
    ui: {input: props => props},
    localDT: () => '2026-12-31T18:00',
  });
  const fieldInput = 'function fieldInput(' + html.split('function fieldInput(')[1].split('\nfunction ')[0];
  vm.runInContext(source + '\n' + fieldInput, forms);
  const date = {type: 'date', default: 'today'};
  assert.equal(forms.fieldInput('starts_on', date, 'today', null).i.value, '2027-01-01');
  assert.equal(forms.fieldInput('starts_on', date, '2026-12-30', {id: 'entry'}).i.value, '2026-12-30');
});
