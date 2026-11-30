# D-0305: Private browser query gateway

The optional browser path uses a separately installed same-user Unix gateway
for bounded typed run-list and run-summary reads. The gateway provisions one
canonical authority and a source allowlist and uses an authenticated loopback
canonical client. Kernel peer UID and private socket permissions bind its local
peer; they do not distinguish processes with the same UID or authenticate a
browser holder. An owner-managed same-origin HTTPS proxy must authenticate that
holder and forward only authorized requests to the socket.

This local profile avoids exposing canonical credentials to browser code and
keeps renderer dependencies out of headless package graphs. It does not claim
session lifecycle, remotely deployed proxy behavior, browser qualification,
or proof that a dropped HTTP request has stopped backend work. Revisit the
boundary before adding session management, streaming, writes, or remote access.

An explicitly provisioned Activity profile may be enabled on a dedicated socket
for one holder authenticated by the operator-managed proxy. It requires the
operator to attest that the provisioned sources are not shared across tenants
with different rights. Same-user socket access does not authenticate the holder
or establish tenant isolation. The profile requires an explicit half-open time
range no longer than 24 hours, buckets of at least one second and at most 1,024
intersecting buckets. It keeps subsequent pages on the first page's complete
snapshot. Activity remains disabled by default.
