'use strict';
// node assemble.cjs /absolute/trunk-dist /absolute/new-output
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const zlib = require('node:zlib');
const assert = require('node:assert/strict');
const [dist, output] = process.argv.slice(2);
assert.ok(process.argv.length === 4 && path.isAbsolute(dist) && path.isAbsolute(output), 'two absolute paths required');
assert.ok(!fs.existsSync(output), 'output must not exist');
const sha = data => crypto.createHash('sha256').update(data).digest('hex');
const input = fs.readdirSync(dist).filter(x => x !== '.trunk-lock').sort();
const one = re => { const match = input.filter(x => re.test(x)); assert.equal(match.length, 1, `expected one ${re}`); return match[0]; };
const names = ['index.html', one(/^style-[a-f0-9]+\.css$/), one(/^fabric-ui-dom-[a-f0-9]+\.js$/), one(/^fabric-ui-dom-[a-f0-9]+_bg\.wasm$/)];
assert.deepEqual(input, [...names].sort(), 'unexpected Trunk output');
for (const name of names) { const s = fs.lstatSync(path.join(dist,name)); assert.ok(s.isFile() && !s.isSymbolicLink() && s.size > 0 && s.size <= 8*1024*1024); }
if (fs.existsSync(path.join(dist,'.trunk-lock'))) assert.equal(fs.statSync(path.join(dist,'.trunk-lock')).size, 0);
const scope = '/pwa/app/';
let html = fs.readFileSync(path.join(dist,'index.html'),'utf8');
for (const name of names.slice(1)) {
  const target = '/' + name;
  assert.ok(html.includes(target), `missing ${target}`);
  html = html.replaceAll(target, scope + name);
}
assert.ok(!/\b(?:href|src)=["']\/(?!pwa\/app\/)/.test(html), 'unhandled root URL');
html = html.replace('</head>', `<link rel="manifest" href="${scope}manifest.webmanifest"><link rel="apple-touch-icon" href="${scope}icon-180.png"><script defer src="${scope}status.js"></script></head>`);
assert.ok(html.includes('manifest.webmanifest') && html.includes('</body>'));
assert.ok(html.includes('<script type="module">'), 'missing Trunk module');
html = html.replace('<script type="module">', '<script type="module">\nif (!navigator.serviceWorker?.controller) throw new Error("Enable the public shell from /pwa/ first");');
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
const status = fs.readFileSync(path.join(__dirname,'status.js'));
const manifest = Buffer.from(JSON.stringify({id:scope, name:'Fabric investigation', short_name:'Fabric', start_url:scope+'index.html', scope, display:'standalone', background_color:'#132b3e', theme_color:'#132b3e', icons:[{src:scope+'icon-192.png',sizes:'192x192',type:'image/png',purpose:'any maskable'},{src:scope+'icon-512.png',sizes:'512x512',type:'image/png',purpose:'any maskable'}]})+'\n');
const files = new Map([['index.html',Buffer.from(html)], ...names.slice(1).map(n=>[n,fs.readFileSync(path.join(dist,n))]), ['manifest.webmanifest',manifest], ['status.js',status], ...[180,192,512].map(n=>[`icon-${n}.png`,png(n)])]);
const types = {'.html':'text/html','.css':'text/css','.js':'text/javascript','.wasm':'application/wasm','.png':'image/png','.webmanifest':'application/manifest+json'};
const assets = [...files].sort(([a],[b])=>a.localeCompare(b,'en')).map(([name,data])=>({path:name,size:data.length,sha256:sha(data),type:types[path.extname(name)]}));
assert.ok(assets.reduce((n,a)=>n+a.size,0) <= 8*1024*1024);
const template = fs.readFileSync(path.join(__dirname,'cache-worker.js'),'utf8');
const scopeId = sha(scope), generation = sha(JSON.stringify({scopeId,scope,assets,worker:sha(template)}));
const descriptor = {scopeId,generation,scopePath:scope,assets};
fs.mkdirSync(output, {mode:0o700}); fs.mkdirSync(path.join(output,'app'));
for (const [name,data] of files) fs.writeFileSync(path.join(output,'app',name),data);
fs.writeFileSync(path.join(output,'app','sw.js'),`const SHELL = ${JSON.stringify(descriptor)};\n`+template);
fs.copyFileSync(path.join(__dirname,'setup.html'),path.join(output,'index.html'));
fs.copyFileSync(path.join(__dirname,'setup.js'),path.join(output,'setup.js'));
fs.writeFileSync(path.join(output,'build.json'),JSON.stringify(descriptor,null,2)+'\n');
console.log(`assembled ${generation} (${assets.length} public assets)`);
