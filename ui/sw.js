// Keelson's service worker (served at /sw.js, see crates/keelson-core/src/pwa.rs).
// It keeps the app shell only, so the installed app opens and can say it is
// offline. Business data, sign-in, documents and files are never kept or
// answered from here: those requests go straight to the server.
const SHELL = 'keelson-shell-__VERSION__-swr1';
const FILES = ['/', '/manifest.webmanifest', '/assets/icon.png?v=2', '/assets/icon-512.png', '/assets/icon-maskable-512.png', '/assets/badge.png'];
const NETWORK_ONLY = ['/api/', '/mcp', '/oauth/', '/sw.js', '/app-icon.png', '/documents', '/files'];

self.addEventListener('install', e => {
  e.waitUntil(caches.open(SHELL).then(c => c.addAll(FILES)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', e => {
  e.waitUntil(caches.keys().then(ks => Promise.all(ks.filter(k => k.startsWith('keelson-shell-') && k !== SHELL).map(k => caches.delete(k)))).then(() => self.clients.claim()));
});

self.addEventListener('fetch', e => {
  const r = e.request, u = new URL(r.url);
  if (r.method !== 'GET' || u.origin !== location.origin || NETWORK_ONLY.some(p => u.pathname.startsWith(p))) return;
  // the page asked to load past the kept copy (`/?signin=`): a sign-in gate in front of the site
  // must get the chance to show its own page, so this load goes to the network as it is
  if (r.mode === 'navigate' && u.searchParams.has('signin')) return;
  if (r.mode === 'navigate' && u.pathname === '/') {
    const cached = caches.open(SHELL).then(c => c.match('/'));
    const fresh = cached.then(async old => {
      // Cache Storage does not perform HTTP revalidation itself. Send its
      // validator explicitly; the browser may also merge an HTTP-cache 304.
      const headers = new Headers(r.headers);
      if (old && old.headers.get('ETag')) headers.set('If-None-Match', old.headers.get('ETag'));
      const res = await fetch(new Request(r, { headers, cache: 'no-cache' }));
      if (res.status === 304 && old) return old;
      if (res.ok) {
        const changed = old && (old.headers.get('ETag') && res.headers.get('ETag')
          ? old.headers.get('ETag') !== res.headers.get('ETag')
          : await old.clone().text() !== await res.clone().text());
        await (await caches.open(SHELL)).put('/', res.clone());
        if (changed) {
          const clients = await self.clients.matchAll({ type: 'window' });
          clients.forEach(c => c.postMessage({ type: 'update-available' }));
        }
      }
      return res;
    });
    e.waitUntil(fresh.then(() => {}, () => {}));
    e.respondWith(cached.then(old => old || fresh));
    return;
  }
  if (u.pathname === '/manifest.webmanifest') {
    e.respondWith(fetch(r).then(async res => {
      if (res.ok) await (await caches.open(SHELL)).put(u.pathname, res.clone());
      return res;
    }).catch(() => caches.match(u.pathname)));
    return;
  }
  if (FILES.includes(u.pathname + u.search)) e.respondWith(caches.match(r).then(m => m || fetch(r)));
});

// The notification's picture: the installed app's own icon, the first `any` icon of the
// manifest (the app's square logo when it has one), else Keelson's. Never fails.
const appIcon = () => caches.match('/manifest.webmanifest').then(r => r ? r.json() : null).then(m => {
  const i = ((m && m.icons) || []).find(i => i && typeof i.src === 'string' && (i.purpose || 'any').split(' ').includes('any'));
  return i && i.src.startsWith('/') && !i.src.startsWith('//') ? i.src : '/assets/icon.png?v=2';
}).catch(() => '/assets/icon.png?v=2');

// Web Push (keelson-core push.rs): the payload is only { id, title, body, url }.
// The badge is the small status-bar icon: Android draws it from transparency only.
self.addEventListener('push', e => {
  let d = {};
  try { d = e.data ? e.data.json() : {} } catch (x) { d = { title: e.data ? e.data.text() : '' } }
  e.waitUntil(appIcon().then(icon => self.registration.showNotification(d.title || 'New notification', {
    body: d.body || '', icon, badge: '/assets/badge.png', tag: d.id || undefined, data: { url: d.url || '', id: d.id || '' }
  })).then(() => self.clients.matchAll({ type: 'window' })).then(cs => cs.forEach(c => c.postMessage({ type: 'notification' }))));
});

// A click opens the record the notification is about (in an open window if there is one) and marks it read.
self.addEventListener('notificationclick', e => {
  e.notification.close();
  const d = e.notification.data || {}, u = d.url || '';
  const target = u.startsWith('#') ? '/' + u : u.startsWith('/') && !u.startsWith('//') ? u : '/';
  const read = d.id ? fetch('/api/v1/notifications/' + encodeURIComponent(d.id) + '/read', { method: 'POST', credentials: 'same-origin' }).catch(() => {}) : Promise.resolve();
  e.waitUntil(read.then(() => self.clients.matchAll({ type: 'window', includeUncontrolled: true })).then(cs => {
    const c = cs.find(x => new URL(x.url).origin === location.origin);
    if (c) return c.focus().then(w => (w || c).postMessage({ type: 'open', url: target }));
    return self.clients.openWindow(target);
  }));
});
