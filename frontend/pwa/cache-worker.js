/* Build injects const SHELL = {...} before this file. No runtime discovery. */
'use strict';
const MAX_TOTAL = 8 * 1024 * 1024;
const PREFIX = 'fabric-public-shell-' + SHELL.scopeId + '-';
const NAME = PREFIX + SHELL.generation;
const hex = bytes => Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
function validate() {
  if (!/^[a-f0-9]{64}$/.test(SHELL.scopeId) || !/^[a-f0-9]{64}$/.test(SHELL.generation) || !/^[a-f0-9]{64}$/.test(SHELL.token) || !/^\/[a-zA-Z0-9/_-]+\/$/.test(SHELL.scopePath) ||
      !Array.isArray(SHELL.assets) || !SHELL.assets.length || SHELL.assets.length > 16) throw Error('invalid descriptor');
  let total = 0; const names = new Set();
  for (const a of SHELL.assets) {
    if (!/^[-a-zA-Z0-9._]+$/.test(a.path) || a.path === '.' || a.path === '..' || names.has(a.path) ||
        !Number.isSafeInteger(a.size) || a.size < 1 || a.size > MAX_TOTAL ||
        !/^[a-f0-9]{64}$/.test(a.sha256) || !['text/html', 'text/css', 'text/javascript', 'application/wasm', 'image/png', 'application/manifest+json'].includes(a.type)) throw Error('invalid asset');
    names.add(a.path); total += a.size;
  }
  if (total > MAX_TOTAL) throw Error('asset budget exceeded');
}
async function checked(response, asset) {
  if (!response || response.status !== 200 || response.type === 'opaque' || response.redirected || !response.body) throw Error('invalid response');
  const reader = response.body.getReader(); let count = 0; const parts = [];
  try {
    while (true) {
      const {done, value} = await reader.read(); if (done) break;
      count += value.byteLength; if (count > asset.size) throw Error('oversized asset');
      parts.push(value);
    }
  } finally { reader.releaseLock(); }
  if (count !== asset.size) throw Error('wrong asset size');
  const bytes = new Uint8Array(count); let offset = 0;
  for (const part of parts) { bytes.set(part, offset); offset += part.byteLength; }
  if (hex(await crypto.subtle.digest('SHA-256', bytes)) !== asset.sha256) throw Error('asset digest mismatch');
  return new Response(bytes, {status: 200, headers: {'Content-Type': asset.type, 'Cache-Control': 'no-store'}});
}
validate();
self.addEventListener('install', event => event.waitUntil((async () => {
  // Never modify or delete a generation that may serve existing clients.
  if ((await caches.keys()).includes(NAME)) {
    // Reuse only a completely verified interrupted installation; do not mutate it.
    const existing = await caches.open(NAME);
    for (const asset of SHELL.assets) await checked(await existing.match(new URL(SHELL.scopePath + asset.path, self.location.origin).href), asset);
    return;
  }
  const cache = await caches.open(NAME);
  try {
    for (const asset of SHELL.assets) {
      const url = new URL(SHELL.scopePath + asset.path, self.location.origin).href;
      const controller = new AbortController();
      const deadline = setTimeout(() => controller.abort(), 15000);
      try {
        const response = await fetch(url, {credentials: 'omit', redirect: 'error', cache: 'no-store', signal: controller.signal});
        await cache.put(url, await checked(response, asset));
      } finally { clearTimeout(deadline); }
    }
  } catch (error) { await caches.delete(NAME); throw error; }
})()));
// Activation waits for the previous worker's controlled clients to close.
self.addEventListener('activate', event => event.waitUntil((async () => {
  for (const name of await caches.keys()) {
    if (name.startsWith(PREFIX) && name !== NAME && /^[a-f0-9]{64}$/.test(name.slice(PREFIX.length))) await caches.delete(name);
  }
})()));
self.addEventListener('message', event => {
  if (event.ports.length !== 1) return;
  if (event.data === 'fabric-shell-generation') event.ports[0].postMessage(SHELL.generation);
  if (event.data === 'fabric-shell-token') event.ports[0].postMessage(SHELL.token);
});
self.addEventListener('fetch', event => {
  const url = new URL(event.request.url);
  if (event.request.method !== 'GET' || url.origin !== self.location.origin || !url.pathname.startsWith(SHELL.scopePath)) return;
  const asset = !url.search && !url.hash && SHELL.assets.find(a => url.pathname === SHELL.scopePath + a.path);
  if (!asset) {
    event.respondWith(Promise.resolve(new Response('Unknown shell path.', {status: 404, headers: {'Cache-Control': 'no-store'}})));
    return;
  }
  event.respondWith((async () => {
    try {
      const cache = await caches.open(NAME);
      return await checked(await cache.match(url.href), asset);
    } catch (_) { return new Response('Public shell unavailable; reconnect and retry.', {status: 503, headers: {'Content-Type': 'text/plain', 'Cache-Control': 'no-store'}}); }
  })());
});
