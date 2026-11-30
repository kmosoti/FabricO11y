# Optional private query adapter

This native process serves one scoped query provision on a private Unix socket
for at most 15 minutes. It requires a real, owned mode-0700 parent directory,
creates a mode-0600 socket, and accepts only the process's own UID according
to kernel peer credentials. This is a same-user trust boundary: every process
with that UID is trusted. It is not a browser authentication mechanism.

An independently managed same-origin HTTPS proxy must authenticate one scoped
holder, strip untrusted identity headers, prevent caching, and forward only to
this socket. Configure the exact external Host and Origin. The proxy must not
expose the socket to untrusted local users or add broad CORS. The gateway accepts
only POST `/api/v1/query`; it has four connection slots, closes each connection
after one request, and applies a 15-second connection deadline. For a Host or
Origin denial with valid bounded framing, the gateway discards the declared
body before returning HTTP 403 to the proxy. Request scope must be a subset of
the independently configured authority and origins. The
canonical credential remains in its owner-provisioned file and is checked by
the authenticated canonical client. Backend errors are not returned verbatim.

Arguments, in order: socket path, loopback canonical endpoint, canonical
credential file, expected authority, external Host including any port, matching
HTTPS Origin, then one or more source origins. The socket parent must exist.
A service manager should restart the process only after reauthorizing the holder;
expiry is process lifetime, not browser-session revocation.

Build and test the optional gateway with the Rust toolchain pinned by the
repository:

```sh
cargo build --locked --manifest-path frontend/gateway/Cargo.toml
cargo test --locked --manifest-path frontend/gateway/Cargo.toml
```

The output binary is `fabric-ui-gateway`. The default native packages do not
build, install, or start this adapter.

The optional Activity profile is disabled by default. To provision it, insert
`--activity-holder=HOLDER --activity-isolated-sources` immediately after the
HTTPS Origin and before the source arguments. `HOLDER` is a bounded operator
identifier, not an HTTP identity claim. The second flag is the operator's
attestation that every configured source is isolated to the authorized holder's
trust domain; do not enable this profile when differently authorized tenants
share an origin. Configure one dedicated socket and proxy route for that one
holder. The independently managed proxy must authenticate that holder and route
only that holder to the socket. Same-UID peer checks cannot distinguish local
processes or verify the operator's source-isolation attestation.

Activity requests use the existing query API with explicit half-open start and
end timestamps, a window of at most 24 hours, a bucket of at least one second,
and no more than 1,024 intersecting buckets. Run and resource filters are not
accepted in this profile. The first page can request a backend-selected snapshot;
subsequent pages must send the complete returned snapshot with the cursor. The
backend authenticates cursors and enforces their scope and query identity. Rows
are bounded typed activity aggregates, not raw evidence or a tenant boundary.
