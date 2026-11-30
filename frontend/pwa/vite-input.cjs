// Recognize the complete public Evidence desk build before embedding its assets.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

module.exports = function viteInput(dist) {
  const listing = dir => fs.readdirSync(dir).sort();
  assert.deepEqual(listing(dist), ['assets', 'fabric_app_wasm.wasm', 'index.html']);
  assert.ok(fs.lstatSync(path.join(dist, 'assets')).isDirectory());
  const assets = listing(path.join(dist, 'assets'));
  const css = assets.find(name => /^index-[-\w]+\.css$/.test(name));
  const js = assets.find(name => /^index-[-\w]+\.js$/.test(name));
  assert.ok(css && js);
  assert.deepEqual(assets, [css, js].sort());

  const names = ['index.html', css, js, 'fabric_app_wasm.wasm'];
  const inputPaths = new Map(names.map(name => [
    name, path.join(dist, assets.includes(name) ? 'assets' : '', name),
  ]));
  for (const input of inputPaths.values()) {
    const info = fs.lstatSync(input);
    assert.ok(info.isFile() && info.size > 0 && info.size <= 8 * 1024 * 1024);
  }

  // Only the pinned entry and stylesheet may execute. Never copy incoming HTML.
  const html = fs.readFileSync(inputPaths.get('index.html'), 'utf8');
  assert.match(html, /<meta name="fabric-profile" content="web"\s*\/?>/,
    'PWA packaging requires web-mode Evidence desk assets');
  const script = `<script type="module" crossorigin src="./assets/${js}"></script>`;
  const style = `<link rel="stylesheet" crossorigin href="./assets/${css}">`;
  assert.ok(html.includes(script) && html.includes(style) && html.includes('<div id="app"></div>'));
  const remaining = html.replace(script, '').replace(style, '');
  assert.doesNotMatch(remaining, /<(?:script|link|iframe|object|embed|base|form)\b|\son[a-z]+\s*=|\s(?:href|src)\s*=/i);
  return {names, inputPaths};
};
