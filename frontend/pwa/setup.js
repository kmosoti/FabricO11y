'use strict';
const status = document.getElementById('status');
const open = document.getElementById('open');
document.getElementById('enable').addEventListener('click', async () => {
  open.hidden = true;
  const permitted = location.protocol === 'https:' || (location.protocol === 'http:' && ['localhost','127.0.0.1'].includes(location.hostname));
  if (!permitted || !window.isSecureContext || !('serviceWorker' in navigator)) {
    status.textContent = 'HTTPS or private loopback and service workers are required.'; return;
  }
  try {
    status.textContent = 'Preparing public shell…';
    const buildResponse = await fetch('/pwa/build.json', {credentials:'omit', redirect:'error', cache:'no-store'});
    if (!buildResponse.ok) throw Error('Build unavailable.');
    const build = await buildResponse.json();
    if (!/^[a-f0-9]{64}$/.test(build.generation)) throw Error('Invalid build.');
    const reg = await navigator.serviceWorker.register('/pwa/app/sw.js', {scope:'/pwa/app/', updateViaCache:'none'});
    await reg.update();
    const deadline = Date.now() + 20000;
    while (reg.installing && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve,100));
    if (reg.installing) throw Error('Preparation timed out.');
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
});
