// Keelson's service worker (served at /sw.js, see crates/keelson-core/src/pwa.rs).
// It keeps the app shell only, so the installed app opens and can say it is
// offline. Business data, sign-in, documents and files are never kept or
// answered from here: those requests go straight to the server.
const SHELL = 'keelson-shell-__VERSION__';
const FILES = ['/', '/manifest.webmanifest', '/assets/icon.png?v=2', '/assets/icon-512.png', '/assets/icon-maskable-512.png'];
const NETWORK_ONLY = ['/api/', '/mcp', '/oauth/', '/sw.js', '/app-icon.png'];

self.addEventListener('install', e => {
  e.waitUntil(caches.open(SHELL).then(c => c.addAll(FILES)).then(() => self.skipWaiting()));
});

self.addEventListener('activate', e => {
  e.waitUntil(caches.keys().then(ks => Promise.all(ks.filter(k => k.startsWith('keelson-shell-') && k !== SHELL).map(k => caches.delete(k)))).then(() => self.clients.claim()));
});

self.addEventListener('fetch', e => {
  const r = e.request, u = new URL(r.url);
  if (r.method !== 'GET' || u.origin !== location.origin || NETWORK_ONLY.some(p => u.pathname.startsWith(p))) return;
  if (r.mode === 'navigate' || u.pathname === '/manifest.webmanifest') {
    // the page from the server, so an update shows at once; the kept copy only offline
    e.respondWith(fetch(r).then(res => {
      if (res.ok && (u.pathname === '/' || u.pathname === '/manifest.webmanifest')) { const c = res.clone(); caches.open(SHELL).then(x => x.put(u.pathname, c)) }
      return res;
    }).catch(() => caches.match(u.pathname === '/manifest.webmanifest' ? u.pathname : '/')));
    return;
  }
  if (FILES.includes(u.pathname + u.search)) e.respondWith(caches.match(r).then(m => m || fetch(r)));
});

// Web Push (keelson-core push.rs): the payload is only { id, title, body, url }.
self.addEventListener('push', e => {
  let d = {};
  try { d = e.data ? e.data.json() : {} } catch (x) { d = { title: e.data ? e.data.text() : '' } }
  e.waitUntil(self.registration.showNotification(d.title || 'New notification', {
    body: d.body || '', icon: '/assets/icon.png?v=2', badge: '/assets/icon.png?v=2', tag: d.id || undefined, data: { url: d.url || '', id: d.id || '' }
  }).then(() => self.clients.matchAll({ type: 'window' })).then(cs => cs.forEach(c => c.postMessage({ type: 'notification' }))));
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
