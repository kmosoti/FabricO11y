# Experimental public shell cache

This directory is a source-only building block, not an installable application
or a qualified PWA. `cache-worker.js` defines an isolated worker cache installer
for a build-generated `SHELL` descriptor injected before the worker source.
The descriptor supplies `generation` (64 lowercase hexadecimal characters),
`scopePath` (an absolute same-origin path ending in `/`), and `assets`, an
array of `{path, size, sha256, type}`. Every path must be a direct child of
the scope and each represents public, credential-free bytes. Total asset bytes
are limited to 8 MiB and entries to 16. Worker script and descriptor are served
over trusted HTTPS. SHA-256 detects disagreement with the build descriptor; it
does not authenticate the origin or provide a signature.

The installer fetches each exact URL with credentials omitted, redirect refused
and `no-store`, verifies bytes and only completes installation after all assets
are cached. A failed installation deletes its incomplete cache. For controlled
clients, exact listed GET paths are served only from the verified cache; missing
or corrupted entries return an explicit 503 and never fall back to network.
All other traffic bypasses this worker, including API calls. No `skipWaiting`
or `clients.claim` is used. Activation retains old caches: safe multi-client
retirement and storage bounds remain unresolved. Repeated versions therefore
need owner cleanup only after no clients use them.

No generator, registration UI, web manifest, icons, navigation/bootstrap
protocol, version cleanup, update/status UX, browser integration, or mobile
qualification is provided by this slice. In particular, uncontrolled navigation
can still use the network. Do not deploy this building block as an offline app
until those paths are designed and independently tested. Existing static
archives and browser behavior are unchanged.

Run the source-level negative fixture with `node frontend/pwa/worker-test.cjs`.
