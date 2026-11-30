// Test the archive boundary with a minimal public build fixture.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const temp = process.env.TMPDIR;
assert.ok(temp && path.isAbsolute(temp), 'set TMPDIR to disk-backed scratch');
const root = fs.mkdtempSync(path.join(temp, 'fabric-pwa-vite-'));
try {
  const dist = path.join(root, 'dist');
  const bundle = path.join(root, 'package');
  const css = 'index-1234_ab.css', js = 'index-A0_b-9.js';
  const entry = profile => `<!doctype html><html><head><meta name="fabric-profile" content="${profile}"><script type="module" crossorigin src="./assets/${js}"></script><link rel="stylesheet" crossorigin href="./assets/${css}"></head><body><div id="app"></div></body></html>`;
  fs.mkdirSync(path.join(dist, 'assets'), { recursive: true });
  fs.writeFileSync(path.join(dist, 'assets', js), 'export {};');
  fs.writeFileSync(path.join(dist, 'assets', css), 'body { color: navy; }');
  fs.writeFileSync(path.join(dist, 'fabric_app_wasm.wasm'), Buffer.from('0061736d01000000', 'hex'));
  fs.writeFileSync(path.join(dist, 'index.html'), entry('web'));
  const run = (script, ...args) => spawnSync(process.execPath, [path.join(__dirname, script), ...args], {encoding: 'utf8'});
  const assembled = run('assemble.cjs', dist, bundle);
  assert.equal(assembled.status, 0, assembled.stderr);
  const verified = run('verify-package.cjs', bundle, dist);
  assert.equal(verified.status, 0, verified.stderr);
  const startup = fs.readFileSync(path.join(bundle, 'app/index.html'), 'utf8');
  const gate = startup.indexOf('Stale shell');
  assert.ok(gate >= 0 && gate < startup.indexOf(`await import('/pwa/app/${js}')`));
  const app = startup.indexOf('<div id="app"></div>');
  const status = startup.indexOf('<p id="shell-status"');
  assert.ok(status >= 0 && app > status);
  assert.ok(!startup.includes('TrunkApplicationStarted'));
  fs.writeFileSync(path.join(dist, 'index.html'), entry('desktop'));
  const wrong = path.join(root, 'wrong-profile');
  assert.notEqual(run('assemble.cjs', dist, wrong).status, 0);
  assert.ok(!fs.existsSync(wrong));
  fs.writeFileSync(path.join(dist, 'index.html'), entry('web'));
  fs.writeFileSync(path.join(dist, 'assets', 'extra.js'), '');
  assert.notEqual(run('assemble.cjs', dist, wrong).status, 0);
  assert.ok(!fs.existsSync(wrong));
  console.log('Vite package, profile and public asset checks passed');
} finally {
  fs.rmSync(root, { recursive: true, force: true });
}
