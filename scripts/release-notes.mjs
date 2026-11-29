#!/usr/bin/env node
// Keelson's release notes come from one file, release-notes.json. This script
// turns it into what people read:
//
//   node scripts/release-notes.mjs              write the website's release notes
//                                               (site/public/releases.html) and the
//                                               version shown on the home page
//   node scripts/release-notes.mjs --check      fail if those are out of date, or the
//                                               file is invalid (CI runs this)
//   node scripts/release-notes.mjs --github v0.0.6
//                                               print the GitHub release text for a tag;
//                                               fails if the tag has no entry
//
// No dependencies: plain Node 18 or later.
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const SITE = 'https://keelson.ossmalaysia.com';
const REPO = 'https://github.com/ossmalaysia/keelson';
const PAGE = join(ROOT, 'site/public/releases.html');
const HOME = join(ROOT, 'site/public/index.html');
const START = '<!-- release-notes:start (generated from release-notes.json by scripts/release-notes.mjs; edit that file) -->';
const END = '<!-- release-notes:end -->';

function fail(msg) {
  console.error('release-notes: ' + msg);
  process.exit(1);
}

function load() {
  let data;
  try {
    data = JSON.parse(readFileSync(join(ROOT, 'release-notes.json'), 'utf8'));
  } catch (e) {
    fail('cannot read release-notes.json: ' + e.message);
  }
  const problems = [];
  const text = (v, where) => { if (typeof v !== 'string' || !v.trim()) problems.push(where + ' must be non-empty text'); };
  const list = (v, where) => {
    if (!Array.isArray(v) || v.length === 0) problems.push(where + ' must list at least one change');
    else v.forEach((c, i) => text(c, where + '[' + i + ']'));
  };
  if (data.next) {
    text(data.next.summary, 'next.summary');
    list(data.next.changes, 'next.changes');
  }
  if (!Array.isArray(data.releases) || data.releases.length === 0) problems.push('releases must list at least one release');
  const seen = new Set();
  let prev = null;
  for (const [i, r] of (data.releases || []).entries()) {
    const where = 'releases[' + i + ']';
    if (!/^\d+\.\d+\.\d+$/.test(r.version || '')) problems.push(where + '.version must look like 1.2.3');
    if (!/^\d{4}-\d{2}-\d{2}$/.test(r.date || '')) problems.push(where + '.date must be YYYY-MM-DD');
    text(r.summary, where + '.summary');
    list(r.changes, where + '.changes');
    if (seen.has(r.version)) problems.push('version ' + r.version + ' is listed twice');
    seen.add(r.version);
    if (prev && compare(r.version, prev.version) >= 0) problems.push('releases must be newest first: ' + r.version + ' comes after ' + prev.version);
    prev = r;
  }
  // The version being built must have notes, so a release can't go out without them.
  const cargo = (readFileSync(join(ROOT, 'Cargo.toml'), 'utf8').match(/^version\s*=\s*"([^"]+)"/m) || [])[1];
  if (cargo && !seen.has(cargo)) problems.push('Cargo.toml is at ' + cargo + ' but release-notes.json has no entry for it: move the "next" changes into a ' + cargo + ' release');
  if (problems.length) fail('release-notes.json:\n  ' + problems.join('\n  '));
  return data;
}

function compare(a, b) {
  const x = a.split('.').map(Number), y = b.split('.').map(Number);
  for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] - y[i];
  return 0;
}

const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

// `code`, **bold** and [text](https://...) to HTML; everything else escaped.
function inline(s) {
  const codes = [];
  let out = esc(s).replace(/`([^`]+)`/g, (_, c) => '\u0000' + (codes.push(c) - 1) + '\u0000');
  out = out.replace(/\*\*(.+?)\*\*/g, '<b>$1</b>');
  out = out.replace(/\[([^\]]+)\]\((https:\/\/[^)\s]+)\)/g, '<a href="$2">$1</a>');
  return out.replace(/\u0000(\d+)\u0000/g, (_, i) => '<code>' + codes[Number(i)] + '</code>');
}

function nice(date) {
  const [y, m, d] = date.split('-').map(Number);
  return d + ' ' + ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'][m - 1] + ' ' + y;
}

function sections(data) {
  const li = (c) => '        <li>' + inline(c) + '</li>';
  const parts = [];
  if (data.next) {
    parts.push([
      '    <section class="release" id="next">',
      '      <h2>Next release <span class="tag">Not released yet</span></h2>',
      '      <p class="summary">' + inline(data.next.summary) + '</p>',
      '      <ul>', ...data.next.changes.map(li), '      </ul>',
      '    </section>'].join('\n'));
  }
  data.releases.forEach((r, i) => {
    const id = 'v' + r.version;
    parts.push([
      '    <section class="release" id="' + id + '">',
      '      <h2><a href="#' + id + '">' + r.version + '</a> <span class="meta">' + nice(r.date) + '</span>' + (i === 0 ? ' <span class="tag">Latest</span>' : '') + '</h2>',
      '      <p class="summary">' + inline(r.summary) + '</p>',
      '      <ul>', ...r.changes.map(li), '      </ul>',
      '      <p class="links-row"><a href="' + REPO + '/releases/tag/' + id + '">Downloads and checksums</a></p>',
      '    </section>'].join('\n'));
  });
  return parts.join('\n\n');
}

function renderPage(data, html) {
  const a = html.indexOf(START), b = html.indexOf(END);
  if (a < 0 || b < a) fail('site/public/releases.html has no release-notes markers');
  return html.slice(0, a + START.length) + '\n' + sections(data) + '\n    ' + html.slice(b);
}

function renderHome(data, html) {
  const v = data.releases[0].version;
  return html
    .replace(/early release \(v\d+\.\d+\.\d+/, 'early release (v' + v)
    .replace(/"softwareVersion": "\d+\.\d+\.\d+"/, '"softwareVersion": "' + v + '"');
}

function github(data, tag) {
  const v = tag.replace(/^v/, '');
  const r = data.releases.find((x) => x.version === v);
  if (!r) fail('no entry for ' + tag + ' in release-notes.json');
  return [
    r.summary, '',
    ...r.changes.map((c) => '- ' + c), '',
    '**Install or update:** run the install command again ([Get started](' + SITE + '/#start)), `npm install -g @ossmalaysia/keelson@' + v + '`, or `docker pull ghcr.io/ossmalaysia/keelson:' + v + '`. Your data and contract are unchanged.', '',
    'Release notes for every version: ' + SITE + '/releases#v' + v, ''].join('\n');
}

const args = process.argv.slice(2);
const data = load();
if (args[0] === '--github') {
  if (!args[1]) fail('usage: --github v1.2.3');
  process.stdout.write(github(data, args[1]));
} else {
  const page = readFileSync(PAGE, 'utf8'), home = readFileSync(HOME, 'utf8');
  const newPage = renderPage(data, page), newHome = renderHome(data, home);
  if (args[0] === '--check') {
    const stale = [[page, newPage, 'site/public/releases.html'], [home, newHome, 'site/public/index.html']].filter(([o, n]) => o !== n).map((x) => x[2]);
    if (stale.length) fail(stale.join(' and ') + ' out of date with release-notes.json: run  node scripts/release-notes.mjs');
    console.log('release notes up to date (' + data.releases.length + ' releases, latest ' + data.releases[0].version + ')');
  } else {
    writeFileSync(PAGE, newPage);
    writeFileSync(HOME, newHome);
    console.log('wrote site/public/releases.html and the home page version (latest ' + data.releases[0].version + ')');
  }
}
