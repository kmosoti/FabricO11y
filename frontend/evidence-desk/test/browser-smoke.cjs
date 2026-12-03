// Synthetic browser smoke; this server does not implement product authentication.
const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const dist = path.resolve(process.argv[2]);
const fixtures = path.resolve(__dirname, '../../fixtures');
const profile = process.env.UI_PROFILE;
const driver = process.env.CHROMEDRIVER;
const chrome = process.env.CHROME;
if (!profile || !driver || !chrome) throw Error('UI_PROFILE, CHROMEDRIVER and CHROME required');
let mode = 'normal';
const requests = [];
const maxRequests = 12;
let heldResponse = null;
let heldClosed = false;
const server = http.createServer((req, res) => {
  if (req.method === 'POST' && req.url === '/api/v1/query') {
    let chunks = [], length = 0;
    req.on('data', c => { length += c.length; if (length > 262144) req.destroy(); else chunks.push(c); });
    req.on('end', () => {
      try {
        const q = JSON.parse(Buffer.concat(chunks));
        if (requests.length >= maxRequests) { res.writeHead(429); return res.end(); }
        requests.push(q);
        if (mode === 'denied') { res.writeHead(403); return res.end(); }
        if (mode === 'held') {
          heldResponse = res;
          res.on('close', () => { heldClosed = true; });
          return;
        }
        const file = q.operation.operation === 'list_runs' ? (q.cursor ? 'second.json' : 'first.json') : q.operation.operation === 'run_summary' ? 'detail.json' : null;
        if (!file) { res.writeHead(400); return res.end(); }
        res.writeHead(200, {'Content-Type':'application/json','Cache-Control':'no-store'});
        if (mode === 'wide') { const payload = JSON.parse(fs.readFileSync(path.join(fixtures,file))); payload.rows[0].count = '18446744073709551615'; payload.coverage.snapshot.alpha = '18446744073709551615'; return res.end(JSON.stringify(payload)); }
        if (mode === 'collision') {
          const payload = JSON.parse(fs.readFileSync(path.join(fixtures,file)));
          const a = {kind:'legacy',origin:'alpha',producer:'a / b',generation:'c',run_id:'d'};
          const b = {kind:'legacy',origin:'alpha',producer:'a',generation:'b',run_id:'c / d'};
          if (q.operation.operation === 'list_runs') payload.rows = [{...payload.rows[0],run:a},{...payload.rows[0],run:b}];
          else payload.rows[0].run = q.filter.run;
          return res.end(JSON.stringify(payload));
        }
        res.end(fs.readFileSync(path.join(fixtures,file)));
      } catch { res.writeHead(400); res.end(); }
    });
    return;
  }
  const name = req.url === '/' ? 'index.html' : req.url.slice(1);
  if (req.method !== 'GET' || !/^(?:assets\/)?[a-zA-Z0-9._-]+$/.test(name)) { res.writeHead(404); return res.end(); }
  const ext = path.extname(name), types = {'.html':'text/html','.js':'text/javascript','.wasm':'application/wasm','.css':'text/css'};
  if (!types[ext]) { res.writeHead(404); return res.end(); }
  fs.readFile(path.join(dist,name), (err, bytes) => { if (err) { res.writeHead(404); return res.end(); } res.writeHead(200, {'Content-Type':types[ext]}); res.end(bytes); });
});
async function listen(srv) {
  await Promise.race([
    new Promise((resolve, reject) => {
      srv.once('error', reject);
      srv.listen(0, '127.0.0.1', resolve);
    }),
    delay(5000).then(() => { throw Error('loopback bind timed out'); }),
  ]);
  return srv.address().port;
}
async function call(base, method, route, data, timeoutMs=8000) {
  const r = await fetch(base+route, {method, headers:{'Content-Type':'application/json'}, body:data === undefined ? undefined : JSON.stringify(data), signal:AbortSignal.timeout(timeoutMs)});
  const obj = await r.json(); if (!r.ok) throw Error(`webdriver ${method} ${route}: ${JSON.stringify(obj.value)}`); return obj.value;
}
async function wait(fn, ms=10000) { const end=Date.now()+ms; let last; while(Date.now()<end) { try { last=await fn(); if(last) return last; } catch(e) { last=e.message; } await delay(100); } throw Error(`timeout: ${last}`); }
(async () => {
  let proc, session, wd;
  try {
    const port = await listen(server);
    const probe = http.createServer();
    const dp = await listen(probe);
    await new Promise((resolve, reject) => probe.close(error => error ? reject(error) : resolve()));
    wd = `http://127.0.0.1:${dp}`;
    proc = spawn(driver, [`--port=${dp}`, '--allowed-ips=127.0.0.1'], {stdio:'inherit'});
    let spawnError;
    proc.on('error', error => { spawnError = error; });
    await wait(async () => {
      if (spawnError) throw spawnError;
      if (proc.exitCode !== null) throw Error(`chromedriver exited ${proc.exitCode}`);
      return (await call(wd, 'GET', '/status')).ready;
    });
    // A cold hosted runner can take longer to start Chrome than ordinary commands.
    const sessionStarted = Date.now();
    try {
      session=(await call(wd,'POST','/session',{capabilities:{alwaysMatch:{browserName:'chrome','goog:chromeOptions':{binary:chrome,args:['--headless=new','--disable-dev-shm-usage','--no-first-run','--disable-background-networking','--disable-component-update','--disable-sync','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',`--user-data-dir=${profile}`]}}}},30000)).sessionId;
      console.log(`webdriver POST /session completed in ${Date.now() - sessionStarted} ms`);
    } catch (error) {
      throw new Error(`webdriver POST /session failed after ${Date.now() - sessionStarted} ms: ${error.message}`, {cause:error});
    }
    const base=`/session/${session}`;
    const cmd=(method, route, data)=>call(wd,method,base+route,data);
    const js=(script,...args)=>cmd('POST','/execute/sync',{script,args});
    const find=async selector=>(await cmd('POST','/element',{using:'css selector',value:selector}))['element-6066-11e4-a52e-4f735466cecf'];
    const ref=id=>({'element-6066-11e4-a52e-4f735466cecf':id});
    const keys=(id,text)=>cmd('POST',`/element/${id}/value`,{text});
    // Audit the populated interaction states, including content rendered after a query.
    const axeSource = fs.readFileSync(require.resolve('axe-core/axe.min.js'), 'utf8');
    async function checkAccessibility(state) {
      const result = await cmd('POST', '/execute/async', {
        script: `
          const done = arguments[0];
          axe.run(document, {
            runOnly: {type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']},
          }).then(result => done({
            violations: result.violations.map(rule => ({
              rule: rule.id, targets: rule.nodes.map(node => node.target),
            })),
            incomplete: result.incomplete.map(rule => rule.id),
          })).catch(error => done({error: String(error)}));
        `,
        args: [],
      });
      assert.ok(!result.error, state + ': ' + result.error);
      assert.deepEqual(result.violations, [], state + ': ' + JSON.stringify(result.violations));
      if (result.incomplete.length) {
        console.log(state + ' needs manual review for ' + result.incomplete.join(', '));
      }
    }
    const status=()=>js("return document.querySelector('[role=status]')?.textContent");
    await cmd('POST','/timeouts',{implicit:0,pageLoad:15000,script:5000});
    await cmd('POST','/window/rect',{width:1200,height:850});
    await cmd('POST','/url',{url:`http://127.0.0.1:${port}/`});
    await wait(()=>js("return document.querySelectorAll('form input').length === 2"));
    const labels=await js("return [...document.querySelectorAll('form input')].map(x=>[...x.labels].map(l=>l.innerText).join(' '))");
    assert.match(labels[0],/Authority/); assert.match(labels[1],/Sources/);
    await keys(await find('form label:nth-of-type(1) input'),'auth-1'); await keys(await find('form label:nth-of-type(2) input'),'alpha');
    let submit=await find('button[type=submit]');
    await js('arguments[0].focus()',ref(submit));
    assert.equal(await js('return document.activeElement === arguments[0]',ref(submit)), true);
    const contrast = () => js(String.raw`const s = getComputedStyle(arguments[0]);
      const rgb = x => x.match(/\d+(?:\.\d+)?/g).slice(0,3).map(Number).map(v => { const c = v / 255; return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; });
      const lum = x => { const [r,g,b] = rgb(x); return 0.2126*r + 0.7152*g + 0.0722*b; };
      const a = lum(s.color), b = lum(s.backgroundColor); return (Math.max(a,b)+0.05)/(Math.min(a,b)+0.05);`, ref(submit));
    assert.ok((await contrast()) >= 4.5, 'focused primary button contrast below 4.5:1');
    await cmd('POST','/actions',{actions:[{type:'pointer',id:'mouse',parameters:{pointerType:'mouse'},actions:[{type:'pointerMove',duration:0,origin:ref(submit),x:0,y:0}]}]});
    assert.equal(await js('return arguments[0].matches(":hover")',ref(submit)), true);
    assert.ok((await contrast()) >= 4.5, 'hovered primary button contrast below 4.5:1');
    await keys(submit,'\uE007');
    await wait(async()=>await status()==='Results ready');
    assert.equal(requests.at(-1).operation.operation,'list_runs'); assert.deepEqual(requests.at(-1).scope,['alpha']); assert.equal(requests.at(-1).authority,'auth-1');
    const run='00000000-0000-4000-8000-000000000001'; let button=await find('button.row');
    await js('arguments[0].focus()',ref(button)); await keys(button,'\uE007');
    await wait(async()=>requests.at(-1)?.operation?.operation==='run_summary' && await status()==='Results ready');
    await js(axeSource);
    await checkAccessibility('Run summary');
    assert.deepEqual(requests.at(-1).snapshot,{alpha:'3'}); assert.equal(requests.at(-1).filter.run.run_id,run); assert.equal(requests.at(-1).cursor,null);
    assert.ok(await js("return document.querySelector('.results .section-title span').textContent.trim() === '1 run' && document.querySelector('.row').textContent.includes('1 observation · 0 errors')"));
    assert.ok(await js("return !document.querySelector('.summary').textContent.includes('Choose a run') && document.querySelector('.coverage').textContent.includes('Pagination complete') && document.querySelector('.coverage').textContent.includes('gap-1')"));
    await wait(()=>js("return document.activeElement.id==='results-heading'"));
    const pairs=await js("return Object.fromEntries([...document.querySelectorAll('main section dl')].flatMap(d=>[...d.querySelectorAll('dt')].map(x=>[x.textContent,x.nextElementSibling.textContent])))");
    assert.equal(pairs.Observations,'1'); assert.equal(pairs['Minimum (ns)'],'5'); assert.equal(pairs['Exact mean (ns)'],'5 / 1');
    const columns = () => js("return getComputedStyle(document.querySelector('.desk')).gridTemplateColumns.split(' ').length");
    assert.equal(await columns(), 3);
    await cmd('POST', '/goog/cdp/execute', {
      cmd: 'Emulation.setDeviceMetricsOverride',
      params: {width:900, height:850, deviceScaleFactor:1, mobile:false},
    });
    assert.equal(await columns(), 1);
    assert.ok(await js('return document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1'));
    assert.ok(await js("return document.querySelector('.coverage').textContent.includes('gap-1')"));
    await cmd('POST', '/goog/cdp/execute', {cmd:'Emulation.clearDeviceMetricsOverride', params:{}});
    assert.equal(await columns(), 3);
    const back=await find('.summary .section-title button'); await keys(back,'\uE007'); await wait(async()=>requests.at(-1)?.operation?.operation==='list_runs' && await status()==='Results ready');
    assert.deepEqual(requests.at(-1).snapshot,{alpha:'3'}); await wait(()=>js("return document.activeElement.id==='selected-run'"));
    // Window dimensions do not guarantee content viewport width in headless Chrome.
    await cmd('POST', '/goog/cdp/execute', {
      cmd: 'Emulation.setDeviceMetricsOverride',
      params: {width:320, height:800, deviceScaleFactor:1, mobile:true},
    });
    const narrowRun = await find('button.row');
    await keys(narrowRun, '\uE007');
    await wait(async () => requests.at(-1)?.operation?.operation === 'run_summary' && await status() === 'Results ready');
    assert.equal(requests.at(-1).filter.run.run_id, run);
    assert.ok(await js("return [...document.querySelectorAll('.summary dt')].some(term => term.textContent === 'Observations' && term.nextElementSibling.textContent === '1')"));
    await checkAccessibility('Narrow run summary');
    const widths = await js('return [document.documentElement.scrollWidth, document.documentElement.clientWidth]');
    assert.equal(widths[1], 320, `unexpected viewport ${widths}`);
    assert.ok(widths[0] <= widths[1] + 1, `horizontal overflow ${widths}`);
    await cmd('POST', '/goog/cdp/execute', {cmd:'Emulation.setEmulatedMedia', params:{features:[{name:'forced-colors', value:'active'},{name:'prefers-reduced-motion', value:'reduce'}]}});
    assert.equal(await js("return matchMedia('(forced-colors: active)').matches && matchMedia('(prefers-reduced-motion: reduce)').matches"), true);
    assert.ok(await js('return document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1'));
    await cmd('POST', '/goog/cdp/execute', {cmd:'Emulation.setEmulatedMedia', params:{features:[]}});
    assert.ok(await find('button.row'));
    mode = 'held';
    submit = await find('button[type=submit]');
    await keys(submit, '\uE007');
    await wait(() => heldResponse && status());
    const authorityInput = await find('form label:nth-of-type(1) input');
    await js('arguments[0].focus()', ref(authorityInput));
    await keys(authorityInput, '\uE004'); // Tab to source scope.
    const sourceInput = await find('form label:nth-of-type(2) input');
    assert.equal(await js('return document.activeElement === arguments[0]', ref(sourceInput)), true);
    await keys(sourceInput, '\uE004'); // Disabled submit is skipped while loading.
    assert.equal(await js('return document.activeElement.textContent'), 'Stop waiting');
    const stopButton = await js('return document.activeElement');
    await keys(stopButton['element-6066-11e4-a52e-4f735466cecf'], '\uE007');
    await wait(async () => (await status()).includes('Backend work may still continue'));
    await wait(() => heldClosed);
    await wait(() => js("return document.activeElement.id === 'results-heading'"));
    mode = 'normal';
    const retryButton = await find('.summary button');
    await keys(retryButton, '\uE007');
    await wait(() => js("return document.activeElement.id === 'results-heading'"));
    await wait(async () => (await status()) === 'Results ready');
    assert.equal(requests.at(-1).operation.operation, 'list_runs');
    assert.equal(requests.at(-1).cursor, null);
    // The server observed the aborted connection. Stale reducer responses are
    // exercised by the shared native/Wasm scenario, not this closed socket.
    assert.ok(await find('button.row'));
    mode = 'denied';
    submit = await find('button[type=submit]');
    await keys(submit, '\uE007');
    await wait(async () => (await status()).includes('Access denied'));
    mode = 'normal';
    await keys(await find('.summary button'), '\uE007');
    await wait(async () => (await status()) === 'Results ready');
    mode = 'wide';
    submit = await find('button[type=submit]'); await keys(submit, '\uE007');
    await wait(async () => (await status()) === 'Results ready');
    assert.ok(await js("return document.querySelector('.ledger').textContent.includes('18446744073709551615')"));
    assert.ok(await js("return document.querySelector('.coverage').textContent.includes('18446744073709551615') && document.querySelector('.coverage').textContent.includes('gap-1')"));
    mode = 'collision';
    await keys(await find('button[type=submit]'), '\uE007');
    await wait(() => js('return document.querySelectorAll(".ledger .row").length === 2'));
    assert.equal(await js('const r=[...document.querySelectorAll(".ledger .row strong")]; return r[0].textContent !== r[1].textContent'), true);
    assert.notEqual(await js('return document.querySelector(".ledger li:nth-child(1) .row").textContent'), await js('return document.querySelector(".ledger li:nth-child(2) .row").textContent'));
    const firstLegacy = await find('.ledger li:nth-child(1) button');
    const secondLegacy = await find('.ledger li:nth-child(2) button');
    assert.notEqual(await cmd('GET', `/element/${firstLegacy}/computedlabel`), await cmd('GET', `/element/${secondLegacy}/computedlabel`));
    await keys(await find('.ledger li:nth-child(2) button'), '\uE007');
    await wait(async () => requests.at(-1)?.operation?.operation === 'run_summary' && await status() === 'Results ready');
    assert.equal(await js('return document.querySelectorAll(".row[aria-current=true]").length'), 1);
    assert.equal(await js('return document.querySelector(".ledger li:nth-child(2) .row").id'), 'selected-run');
    await keys(await find('.summary .section-title button'), '\uE007');
    await wait(() => js('return document.activeElement === document.querySelector(".ledger li:nth-child(2) .row")'));
    assert.equal(requests.length, maxRequests, 'unexpected synthetic requests');
    console.log('Synthetic desktop browser smoke passed: list, summary, focus, cancellation, retry, denied, narrow reflow.');
  } finally {
    if(session) { try { await call(wd,'DELETE',`/session/${session}`); } catch {} }
    if (proc && proc.exitCode === null && proc.pid) {
      proc.kill('SIGTERM');
      await Promise.race([new Promise(resolve => proc.once('exit', resolve)), delay(3000)]);
      if (proc.exitCode === null) proc.kill('SIGKILL');
    }
    if (server.listening) {
      server.closeAllConnections();
      await Promise.race([new Promise(resolve => server.close(resolve)), delay(3000)]);
    }
  }
})().catch(e=>{console.error(e); process.exitCode=1;});
