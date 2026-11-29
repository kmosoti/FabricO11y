# Gateway denial framing

A one-request HTTP gateway can close its Unix socket while a reverse proxy
is still writing a request body. In a local reproduction, a complete
request with a missing Origin returned 403. Sending the same headers
before the body caused the gateway to emit 403 and close the socket,
and the later body write failed. A separate reverse-proxy run reported
502 with an upstream socket write failure on the same route.

The bounded drain preserves the Host and Origin decision. When the
request has a valid declared length within the configured size limit,
the gateway discards the body inside the connection deadline and returns
the original 403. It neither evaluates the body nor contacts the backend.
A controlled reverse-proxy fixture returned 200 for allowed queries
before and after 403 responses to wrong and missing Origin. The fixture
used an isolated Unix gateway, canonical receiver and synthetic scoped
holder. [Gateway operation](../../frontend/gateway/README.md)
