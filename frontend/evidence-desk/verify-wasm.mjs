import { access } from 'node:fs/promises';
try { await access(new URL('./public/fabric_app_wasm.wasm', import.meta.url)); }
catch { console.error('Build the Rust Wasm adapter first: ./build-wasm.sh'); process.exitCode = 1; }
