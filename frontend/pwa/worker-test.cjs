'use strict';
// Isolated worker protocol tests. This does not exercise a browser lifecycle.
const assert = require('node:assert/strict');
const crypto = require('node:crypto').webcrypto;
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync(__dirname + '/cache-worker.js', 'utf8');
const bytes = Buffer.from('public shell');
const digest = require('node:crypto').createHash('sha256').update(bytes).digest('hex');
const descriptor = {token:'d'.repeat(64), scopeId:'b'.repeat(64), generation: 'a'.repeat(64), scopePath: '/pwa/app/', assets: [{path:'index.html', size:bytes.length, sha256:digest, type:'text/html'}]};
function harness(makeResponse) {
  const handlers = {}, stores = new Map(), calls = [];
  const caches = {
    keys: async () => [...stores.keys()],
    delete: async n => stores.delete(n),
    open: async n => {
      if (!stores.has(n)) stores.set(n, new Map());
      const store = stores.get(n);
      return {put: async (k,v) => store.set(k,v.clone()), match: async k => store.get(k)?.clone()};
    },
  };
  const self = {location:{origin:'https://example.test'}, addEventListener:(n,f) => { handlers[n] = f; }};
  const context = {SHELL:structuredClone(descriptor), self, caches, URL, Response, Uint8Array, crypto, AbortController, setTimeout, clearTimeout,
    fetch:async (url, options) => { calls.push({url,options}); return makeResponse(); }};
  vm.runInNewContext(source, context);
  const install = () => { let p; handlers.install({waitUntil:x => { p=x; }}); return p; };
  const activate = () => { let p; handlers.activate({waitUntil:x => { p=x; }}); return p; };
  const fetchEvent = (url, method='GET') => { let p; handlers.fetch({request:{url,method}, respondWith:x=>{p=x;}}); return p; };
  const message = data => { let result; handlers.message({data,ports:[{postMessage:value=>{result=value;}}]}); return result; };
  return {install, activate, fetchEvent, message, stores, calls};
}
(async () => {
  let h = harness(() => new Response(bytes));
  await h.install();
  assert.equal(h.message('fabric-shell-token'), descriptor.token);
  assert.equal(h.message('fabric-shell-generation'), descriptor.generation);
  assert.notEqual(h.message('fabric-shell-token'), 'e'.repeat(64));
  assert.equal(h.calls[0].options.credentials, 'omit');
  assert.equal(h.calls[0].options.redirect, 'error');
  assert.equal(await (await h.fetchEvent('https://example.test/pwa/app/index.html')).text(), 'public shell');
  assert.equal(h.fetchEvent('https://example.test/api/v1/query', 'POST'), undefined);
  assert.equal((await h.fetchEvent('https://example.test/pwa/app/private')).status, 404);
  assert.equal((await h.fetchEvent('https://example.test/pwa/app/index.html?x=1')).status, 404);
  assert.equal((await h.fetchEvent('https://example.test/pwa/app/')).status, 404);
  await h.install(); // A verified existing generation can recover without mutation.
  assert.equal(h.stores.size, 1);
  const old = 'fabric-public-shell-' + descriptor.scopeId + '-' + 'c'.repeat(64);
  h.stores.set(old, new Map()); h.stores.set('another-app', new Map());
  await h.activate(); assert.equal(h.stores.has(old), false); assert.equal(h.stores.has('another-app'), true);
  h.stores.get('fabric-public-shell-' + descriptor.scopeId + '-' + descriptor.generation).clear();
  assert.equal((await h.fetchEvent('https://example.test/pwa/app/index.html')).status, 503);
  await assert.rejects(h.install()); // An incomplete cache is not deleted or reused.
  assert.equal(h.stores.size, 2);
  for (const bad of [() => new Response('wrong'), () => new Response(Buffer.alloc(bytes.length+1)), () => new Response(null,{status:403})]) {
    h = harness(bad); await assert.rejects(h.install()); assert.equal(h.stores.size, 0);
  }
  h = harness(() => { throw Error('redirect refused'); });
  await assert.rejects(h.install()); assert.equal(h.stores.size, 0);
  console.log('worker source protocol checks passed');
})().catch(e => { console.error(e); process.exitCode = 1; });
