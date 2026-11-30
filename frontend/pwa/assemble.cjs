'use strict';
// node assemble.cjs /absolute/frontend-dist /absolute/new-output
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const zlib = require('node:zlib');
const assert = require('node:assert/strict');
const [dist, output] = process.argv.slice(2);
assert.ok(process.argv.length === 4 && path.isAbsolute(dist) && path.isAbsolute(output), 'two absolute paths required');
assert.ok(!fs.existsSync(output), 'output must not exist');
const sha = data => crypto.createHash('sha256').update(data).digest('hex');
const scope = '/pwa/app/';
const isVite = fs.existsSync(path.join(dist, 'assets'));
function trunkInput() {
  const input = fs.readdirSync(dist).filter(x => x !== '.trunk-lock').sort();
  const one = re => { const match = input.filter(x => re.test(x)); assert.equal(match.length, 1, `expected one ${re}`); return match[0]; };
  const names = ['index.html', one(/^style-[a-f0-9]+\.css$/), one(/^fabric-ui-dom-[a-f0-9]+\.js$/), one(/^fabric-ui-dom-[a-f0-9]+_bg\.wasm$/)];
  assert.deepEqual(input, [...names].sort(), 'unexpected Trunk output');
  for (const name of names) { const s = fs.lstatSync(path.join(dist,name)); assert.ok(s.isFile() && !s.isSymbolicLink() && s.size > 0 && s.size <= 8*1024*1024); }
  if (fs.existsSync(path.join(dist,'.trunk-lock'))) assert.equal(fs.statSync(path.join(dist,'.trunk-lock')).size, 0);
  const original = fs.readFileSync(path.join(dist,'index.html'),'utf8');
  // Accept only the known Trunk entry structure; never propagate unknown executable code.
  const scripts = [...original.matchAll(/<script\b[^>]*>[\s\S]*?<\/script>/gi)];
  assert.equal(scripts.length, 1, 'unexpected scripts');
  const expectedModule = `<script type="module">\nimport init, * as bindings from '/${names[2]}';\nconst wasm = await init({ module_or_path: '/${names[3]}' });\n\n\nwindow.wasmBindings = bindings;\n\n\ndispatchEvent(new CustomEvent("TrunkApplicationStarted", {detail: {wasm}}));\n\n</script>`;
  assert.equal(scripts[0][0], expectedModule, 'unexpected Trunk module');
  const rest = original.replace(expectedModule, '');
  assert.ok(!/<(?:script|iframe|object|embed|base|form)\b|\son[a-z]+\s*=|javascript:/i.test(rest), 'unexpected executable markup');
  for (const match of rest.matchAll(/(?:href|src)=["']([^"']+)["']/gi)) assert.ok(['/'+names[1],'/'+names[2],'/'+names[3]].includes(match[1]), 'unexpected asset reference');
  return {names, inputPaths: new Map(names.map(name => [name, path.join(dist, name)]))};
}
const {names, inputPaths} = isVite ? require('./vite-input.cjs')(dist) : trunkInput();
const template = fs.readFileSync(path.join(__dirname,'cache-worker.js'),'utf8');
const token = sha(JSON.stringify({version:1, input:names.map(n=>[n,sha(fs.readFileSync(inputPaths.get(n)))]), worker:sha(template)}));
const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"><title>Fabric investigation</title><link rel="stylesheet" href="${scope+names[1]}"><link rel="manifest" href="${scope}manifest.webmanifest"><link rel="apple-touch-icon" href="${scope}icon-180.png"></head><body><p id="shell-status" role="status">Checking public shell…</p>${isVite ? '<div id="app"></div>' : ''}<script type="module">
const status = document.getElementById('shell-status');
try {
  const worker = navigator.serviceWorker?.controller;
  const registration = await navigator.serviceWorker?.getRegistration('${scope}');
  if (!worker || worker !== registration?.active || registration.scope !== new URL('${scope}', location.origin).href || worker.scriptURL !== new URL('${scope}sw.js', location.origin).href) throw Error('Unexpected worker');
  const token = await new Promise((resolve,reject) => {
    const channel = new MessageChannel();
    const timer = setTimeout(() => { channel.port1.close(); reject(Error('Worker timeout')); }, 3000);
    channel.port1.onmessage = event => { clearTimeout(timer); channel.port1.close(); resolve(event.data); };
    worker.postMessage('fabric-shell-token', [channel.port2]);
  });
  if (token !== '${token}' || navigator.serviceWorker.controller !== worker) throw Error('Stale shell');
  ${isVite ? `await import('${scope+names[2]}');` : `const bindings = await import('${scope+names[2]}');
  const wasm = await bindings.default({module_or_path:'${scope+names[3]}'});
  window.wasmBindings = bindings;
  dispatchEvent(new CustomEvent('TrunkApplicationStarted', {detail:{wasm}}));`}
  const showConnectivity = () => { ${isVite ? 'status.hidden = navigator.onLine; ' : ''}status.textContent = navigator.onLine ? 'Browser reports online. Connection and authorization are checked when querying.' : 'Browser reports offline. The public shell is available; queries need a connection and authorization.'; };
  showConnectivity();
  window.addEventListener('online', showConnectivity);
  window.addEventListener('offline', showConnectivity);
} catch (_) { status.textContent = 'Public shell unavailable or stale. Return to /pwa/ and enable it again.'; }
</script></body></html>`;
// A simple high-contrast F mark within the safe central region of each square.
function png(size) {
  const raw = Buffer.alloc((size*4+1)*size);
  for (let y=0; y<size; y++) for (let x=0; x<size; x++) {
    const i=y*(size*4+1)+1+x*4, u=x/size, v=y/size;
    const ink = (u>=.35 && u<.43 && v>=.27 && v<.73) || (u>=.35 && u<.67 && v>=.27 && v<.35) || (u>=.35 && u<.61 && v>=.46 && v<.54);
    raw[i]=ink?255:19; raw[i+1]=ink?255:43; raw[i+2]=ink?255:62; raw[i+3]=255;
  }
  const crc = b => { let c=0xffffffff; for (const v of b) { c^=v; for(let i=0;i<8;i++) c=(c>>>1)^((c&1)?0xedb88320:0); } return (c^0xffffffff)>>>0; };
  const chunk = (name,data) => { const n=Buffer.from(name), l=Buffer.alloc(4), c=Buffer.alloc(4); l.writeUInt32BE(data.length); c.writeUInt32BE(crc(Buffer.concat([n,data]))); return Buffer.concat([l,n,data,c]); };
  const hdr=Buffer.alloc(13); hdr.writeUInt32BE(size); hdr.writeUInt32BE(size,4); hdr[8]=8; hdr[9]=6;
  return Buffer.concat([Buffer.from('89504e470d0a1a0a','hex'),chunk('IHDR',hdr),chunk('IDAT',zlib.deflateSync(raw,{level:9})),chunk('IEND',Buffer.alloc(0))]);
}
const manifest = Buffer.from(JSON.stringify({id:scope, name:'Fabric investigation', short_name:'Fabric', start_url:scope+'index.html', scope, display:'standalone', background_color:'#132b3e', theme_color:'#132b3e', icons:[{src:scope+'icon-192.png',sizes:'192x192',type:'image/png',purpose:'any maskable'},{src:scope+'icon-512.png',sizes:'512x512',type:'image/png',purpose:'any maskable'}]})+'\n');
const files = new Map([['index.html',Buffer.from(html)], ...names.slice(1).map(n=>[n,fs.readFileSync(inputPaths.get(n))]), ['manifest.webmanifest',manifest], ...[180,192,512].map(n=>[`icon-${n}.png`,png(n)])]);
const types = {'.html':'text/html','.css':'text/css','.js':'text/javascript','.wasm':'application/wasm','.png':'image/png','.webmanifest':'application/manifest+json'};
const assets = [...files].sort(([a],[b])=>a.localeCompare(b,'en')).map(([name,data])=>({path:name,size:data.length,sha256:sha(data),type:types[path.extname(name)]}));
assert.ok(assets.reduce((n,a)=>n+a.size,0) <= 8*1024*1024);
const scopeId = sha(scope), generation = sha(JSON.stringify({scopeId,scope,assets,worker:sha(template)}));
const descriptor = {scopeId,generation,token,scopePath:scope,assets};
fs.mkdirSync(output, {mode:0o700}); fs.mkdirSync(path.join(output,'app'));
for (const [name,data] of files) fs.writeFileSync(path.join(output,'app',name),data);
fs.writeFileSync(path.join(output,'app','sw.js'),`const SHELL = ${JSON.stringify(descriptor)};\n`+template);
fs.copyFileSync(path.join(__dirname,'setup.html'),path.join(output,'index.html'));
fs.copyFileSync(path.join(__dirname,'setup.js'),path.join(output,'setup.js'));
fs.writeFileSync(path.join(output,'build.json'),JSON.stringify(descriptor,null,2)+'\n');
console.log(`assembled ${generation} (${assets.length} public assets)`);
