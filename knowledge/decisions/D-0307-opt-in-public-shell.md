# Opt-in public PWA shell

The ordinary static renderer starts directly from its checked build. Operators can separately stage a PWA package when they need a public app shell during an outage. The setup page registers the worker only after an explicit choice. Each generation contains a bounded list of public files with exact lengths and digests, and the application starts under an active worker for that exact generation.

Cache only the listed same-origin public assets. Fetch those assets without credentials or redirects. Authenticated queries and credential handling stay with the browser and its separately provisioned proxy and gateway. An offline status describes shell availability. A new generation waits for older controlled tabs to close, then removes its own scope's retired generations. Rollback uses explicit redeployment and the normal activation lifecycle.

Build the optional archive in develop preflight from the same optimized inputs as the ordinary static profile. The archive carries its own source, tool, asset and checksum metadata. The release qualification workflow has separate native artifact requirements. Installed-device, provider quota and authenticated browser behavior require their own evidence. [Optional PWA setup](../../frontend/pwa/README.md) · [Release preflight](../../docs/release-promotion.md)
