// Offline support: the app shell is cached so the app opens and works at work
// with no connection to your PC. Data lives in the phone's storage, not here.
const CACHE = 'revest-v11';
// Paths are relative to this file, so the same app works at the PC's root and at a web
// address with a folder (https://<user>.github.io/earnings/).
const SHELL = ['./', 'index.html', 'app.js', 'style.css', 'manifest.webmanifest',
  'pkg/wage_wasm.js', 'pkg/wage_wasm_bg.wasm', 'apple-touch-icon.png', 'icon-192.png', 'icon-512.png',
  'icon-maskable-192.png', 'icon-maskable-512.png', 'sc-today.png', 'sc-shifts.png', 'sc-pay.png',
  'vendor/pdfjs/pdf.min.js', 'vendor/pdfjs/pdf.worker.min.js'];
const BASE = new URL('./', self.location).pathname;

self.addEventListener('install', e => {
  e.waitUntil(caches.open(CACHE).then(c => c.addAll(SHELL)).then(() => self.skipWaiting()));
});
self.addEventListener('activate', e => {
  e.waitUntil(caches.keys().then(ks => Promise.all(ks.filter(k => k !== CACHE).map(k => caches.delete(k))))
    .then(() => self.clients.claim()));
});
self.addEventListener('fetch', e => {
  const url = new URL(e.request.url);
  if (e.request.method !== 'GET' || url.origin !== location.origin) return;
  if (!url.pathname.startsWith(BASE)) return;
  const rel = url.pathname.slice(BASE.length);
  if (/^(api|setup|ca(-android)?\.crt|export\.csv|phone-setup)/.test(rel)) return; // always live
  const key = e.request.mode === 'navigate' ? BASE + 'index.html' : url.pathname;
  // Serve from cache instantly, refresh the cache in the background when the PC is reachable.
  e.respondWith(caches.open(CACHE).then(async c => {
    const hit = await c.match(key);
    const net = fetch(e.request).then(r => { if (r.ok) c.put(key, r.clone()); return r; }).catch(() => null);
    return hit || (await net) || new Response('Offline', { status: 503 });
  }));
});
