'use strict';
// Check an assembled package against the exact renderer input, before or after archiving.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const assert = require('node:assert/strict');
const [bundle, dist] = process.argv.slice(2);
assert.ok(process.argv.length === 4 && path.isAbsolute(bundle) && path.isAbsolute(dist));
const digest = data => crypto.createHash('sha256').update(data).digest('hex');
const listing = dir => fs.readdirSync(dir).sort();
const file = name => {
  const f = path.join(bundle, name), info = fs.lstatSync(f);
  assert.ok(info.isFile() && !info.isSymbolicLink(), `not a regular file: ${name}`);
  return fs.readFileSync(f);
};
assert.deepEqual(listing(bundle), ['app','build.json','index.html','setup.js']);
assert.ok(fs.lstatSync(path.join(bundle,'app')).isDirectory() && !fs.lstatSync(path.join(bundle,'app')).isSymbolicLink());
file('index.html'); file('setup.js');
const raw = file('build.json'); assert.ok(raw.length <= 16384);
const descriptor = JSON.parse(raw);
assert.equal(descriptor.scopePath, '/pwa/app/');
assert.match(descriptor.scopeId, /^[a-f0-9]{64}$/);
assert.match(descriptor.generation, /^[a-f0-9]{64}$/);
assert.match(descriptor.token, /^[a-f0-9]{64}$/);
assert.ok(Array.isArray(descriptor.assets) && descriptor.assets.length === 8);
const names = descriptor.assets.map(a => a.path);
assert.equal(new Set(names).size, names.length);
const findOne = re => { const matches = names.filter(n => re.test(n)); assert.equal(matches.length,1); return matches[0]; };
const vite = fs.existsSync(path.join(dist, 'assets')) ? require('./vite-input.cjs')(dist) : null;
const [css, js, wasm] = vite ? vite.names.slice(1) : [findOne(/^style-[a-f0-9]+\.css$/), findOne(/^fabric-ui-dom-[a-f0-9]+\.js$/), findOne(/^fabric-ui-dom-[a-f0-9]+_bg\.wasm$/)];
assert.deepEqual([...names].sort(), ['icon-180.png','icon-192.png','icon-512.png','index.html','manifest.webmanifest',css,js,wasm].sort());
assert.deepEqual(listing(path.join(bundle,'app')), [...names,'sw.js'].sort());
for (const a of descriptor.assets) {
  assert.ok(Number.isSafeInteger(a.size) && a.size > 0 && a.size <= 8*1024*1024);
  assert.match(a.sha256, /^[a-f0-9]{64}$/);
  const data=file('app/'+a.path); assert.equal(data.length,a.size); assert.equal(digest(data),a.sha256);
}
assert.ok(descriptor.assets.reduce((n,a)=>n+a.size,0) <= 8*1024*1024);
const expectedWorker = `const SHELL = ${JSON.stringify(descriptor)};\n` + fs.readFileSync(path.join(__dirname,'cache-worker.js'),'utf8');
assert.equal(file('app/sw.js').toString('utf8'),expectedWorker);
for (const name of [css,js,wasm]) assert.deepEqual(file('app/'+name),fs.readFileSync(vite ? vite.inputPaths.get(name) : path.join(dist,name)));
assert.deepEqual(file('index.html'),fs.readFileSync(path.join(__dirname,'setup.html')));
assert.deepEqual(file('setup.js'),fs.readFileSync(path.join(__dirname,'setup.js')));
for (const size of [180,192,512]) {
  const png=file(`app/icon-${size}.png`);
  assert.equal(png.subarray(0,8).toString('hex'),'89504e470d0a1a0a');
  assert.equal(png.readUInt32BE(16),size); assert.equal(png.readUInt32BE(20),size);
}
console.log(`verified PWA generation ${descriptor.generation}`);
