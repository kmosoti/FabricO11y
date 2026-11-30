# Experimental optional PWA package

Assemble a separate package from the browser Evidence desk build with
`node frontend/pwa/assemble.cjs /absolute/evidence-desk/dist /absolute/new-output`.
The Vite profile includes one entry module, one stylesheet and the shared
Rust/Wasm reducer. The assembler checks the input inventory before creating
the public shell. For the existing Trunk profile, supply the Trunk output
directory to the same command. Verify either package with
`node frontend/pwa/verify-package.cjs /absolute/new-output /absolute/frontend-dist`.
Serve its contents at `/pwa/` on an owner-managed HTTPS origin; public
files must be accessible without credentials and without redirects. The owner
continues to provision same-origin authenticated `/api/v1/query` separately.
Use `/pwa/` and deliberately select **Enable public shell** before opening the
application. HTTP is accepted only on localhost or 127.0.0.1 for private tests.

The build emits exact asset lengths and SHA-256 digests, a fixed worker scoped
to `/pwa/app/`, a web manifest and 180, 192 and 512 pixel PNG icons. Digests
check agreement with the build descriptor; they are not signatures. The worker
fetches only listed public files with credentials omitted, refuses redirects,
bounds bytes and waits at most 15 seconds per fetch. Failed installation removes
its incomplete generation. Controlled exact listed GETs are served only after
cache bytes are rechecked; missing or corrupted bytes fail with 503. Other
requests bypass the worker, including all queries and private response bodies.
The entry requires the active worker at the exact scope and script URL to
return its build-bound token before dynamically importing the application.
Unknown paths and query-string GETs inside the application scope return 404;
POST and traffic outside that scope remain network requests.

No forced activation is used. An update waits for old controlled tabs to close;
setup reports a waiting or stale worker and requires explicit retry. Once the
new worker activates, it removes only old caches bearing this exact scope's
owned generation prefix. An existing generation is reused only after every cached asset passes the
size and hash checks. An incomplete or corrupt existing generation is left
untouched: close app tabs and clear the site's storage before retry. Rollback is a deliberate redeployment and uses the same
normal waiting mechanism. Offline means only the public shell may be available;
query results and authorization are never represented as current offline.

This is a draft: browser lifecycle, concurrent tabs, quota eviction, deployment
headers, holder authentication and real iOS/Android installation have not been
qualified. In particular the status text reports browser connectivity hints,
not proof of server reachability. Treat real device accessibility, screen reader,
rotation, keyboard, safe area and cold/warm/offline measurements as outstanding.
The standard web and headless packages remain unchanged.

Run source protocol checks with `node frontend/pwa/worker-test.cjs`.
The Vite package fixture runs with `TMPDIR=/data/tmp node frontend/pwa/vite-package-test.cjs`. These are
not a substitute for browser lifecycle and real-device tests.
