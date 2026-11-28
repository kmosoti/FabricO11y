'use strict';
const status = document.getElementById('status');
const open = document.getElementById('open');
document.getElementById('enable').addEventListener('click', async event => {
  const button = event.currentTarget;
  if (button.disabled) return;
  button.disabled = true;
  open.hidden = true;
  const permitted = location.protocol === 'https:' || (location.protocol === 'http:' && ['localhost','127.0.0.1'].includes(location.hostname));
  if (!permitted || !window.isSecureContext || !('serviceWorker' in navigator)) {
    status.textContent = 'HTTPS or private loopback and service workers are required.'; button.disabled = false; return;
  }
  try {
    status.textContent = 'Preparing public shell…';
    const controller = new AbortController();
    const fetchDeadline = setTimeout(() => controller.abort(), 5000);
    let build;
    try {
      const response = await fetch('/pwa/build.json', {credentials:'omit', redirect:'error', cache:'no-store', signal:controller.signal});
      if (!response.ok || !response.body) throw Error('Build unavailable.');
      const reader = response.body.getReader(); const parts = []; let size = 0;
      try {
        for (;;) { const {done,value} = await reader.read(); if (done) break; size += value.length; if (size > 16384) throw Error('Build descriptor too large.'); parts.push(value); }
      } finally { reader.releaseLock(); }
      const bytes = new Uint8Array(size); let offset=0;
      for (const part of parts) { bytes.set(part,offset); offset += part.length; }
      build = JSON.parse(new TextDecoder('utf-8', {fatal:true}).decode(bytes));
    } finally { clearTimeout(fetchDeadline); }
    if (!/^[a-f0-9]{64}$/.test(build.generation)) throw Error('Invalid build.');
    const expectedScope = new URL('/pwa/app/', location.origin).href;
    const expectedScript = new URL('/pwa/app/sw.js', location.origin).href;
    let reg = await navigator.serviceWorker.getRegistration(expectedScope);
    if (reg) {
      if (reg.scope !== expectedScope || [reg.installing, reg.waiting, reg.active].some(worker => worker && worker.scriptURL !== expectedScript)) throw Error('Unexpected registration.');
      await reg.update();
    } else {
      reg = await navigator.serviceWorker.register(expectedScript, {scope:expectedScope, updateViaCache:'none'});
      if (reg.scope !== expectedScope || [reg.installing, reg.waiting, reg.active].some(worker => worker && worker.scriptURL !== expectedScript)) throw Error('Unexpected registration.');
    }
    const deadline = Date.now() + 20000;
    while ((reg.installing || (reg.active && reg.active.state === 'activating')) && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve,100));
    if (reg.installing || (reg.active && reg.active.state === 'activating')) throw Error('Preparation timed out.');
    if (reg.waiting) { status.textContent = 'An update is waiting. Close all application tabs, then enable again.'; return; }
    if (!reg.active || reg.active.state !== 'activated') throw Error('Shell activation failed.');
    const activeGeneration = await new Promise((resolve, reject) => {
      const channel = new MessageChannel();
      const timer = setTimeout(() => { channel.port1.close(); reject(Error('Worker did not respond.')); }, 3000);
      channel.port1.onmessage = event => { clearTimeout(timer); channel.port1.close(); resolve(event.data); };
      reg.active.postMessage('fabric-shell-generation', [channel.port2]);
    });
    if (activeGeneration !== build.generation) throw Error('Active shell is stale.');
    status.textContent = 'Public shell ready. Open the application; a live query still needs authorization.';
    open.hidden = false;
  } catch (_) { status.textContent = 'Public shell could not be prepared. Check the connection and retry.'; }
  finally { button.disabled = false; }
});
