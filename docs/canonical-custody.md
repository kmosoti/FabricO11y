# Canonical custody

Fabric is the retained authority after a Spindle handoff. A receiver authenticates
one private credential per origin and a separate read credential. Spindle keeps
its original bytes until Fabric confirms a contiguous source prefix. The receipt
binds the authority, persistent origin and source prefix; SDK queue acceptance and
local custody remain separate results.

Build and install the executables with the [collection instructions](collection.md).
The installer also copies `fabric-server`, `fabric-query` and `fabric-mcp`; it
preserves conflicting files and does not activate a receiver or change MCP host
configuration.

Create an owned private state directory and private ASCII credentials of 16–256
bytes. Obtain each Spindle's persistent origin from `spindle status SOCKET`.
Give each origin a different credential. Configure the receiver explicitly:

```json
{
  "listen": "127.0.0.1:19115",
  "storage": "/absolute/private/fabric/control",
  "projection": "/absolute/private/fabric/projection",
  "quota_bytes": 2147483648,
  "projection_quota_bytes": 2147483648,
  "reader_credential_file": "/absolute/private/fabric/reader.key",
  "nodes": [
    {"origin": "SPINDLE_ORIGIN", "credential_file": "/absolute/private/fabric/node.key"}
  ],
  "engine_endpoint": null,
  "max_connections": 16
}
```

Run `fabric-server serve CONFIG.json`. It prints a bounded readiness response and
serves authenticated requests on loopback. For another host, use an authenticated
SSH tunnel, optionally over a VPN. A node credential permits ingestion and
original-byte reads for its origin. A reader can query only configured origins;
reader credentials cannot ingest. Neither the query CLI nor MCP accepts arbitrary
SQL, commands or file access.

The native canonical listener uses framed TCP with a fresh challenge on each
connection. The server requires proof of the configured credential and a MAC
covering the request before dispatch. Application frames sent in place of the
hello or proof are rejected. This profile has no session resumption or TLS
0-RTT. An optional TLS terminator has its own transport policy.

## Connect multiple hosts

1. Start local-only Spindle on each host and record the origin returned by
   `spindle status "$XDG_RUNTIME_DIR/spindle/spindle.sock"`. Preserve its custody
   directory across deployments. Use a fresh store to enroll a distinct source.
2. Configure the receiver with each origin and a different credential file per
   origin. Give each host only the credential for its own origin. Store the
   matching credential in a private file on the host. Provision canonical
   and projection storage separately. The receiver accepts up to 32 configured
   origins and up to 32 concurrent connections.
3. Start the receiver using its private state and use `fabric-query progress`
   with the reader credential to obtain the persistent authority. Set the
   expected authority in each Spindle forwarding configuration before starting
   shadow forwarding. The coupled `install-stack` command configures one
   co-located origin. Use the explicit receiver and node configurations for
   multiple origins.
4. On each remote host, run an authenticated loopback tunnel, such as the
   following foreground SSH session. Set Spindle's forwarding endpoint to
   `127.0.0.1:48200`. The receiver in this example listens on
   `127.0.0.1:19115`.

```sh
ssh -NT -o ExitOnForwardFailure=yes \
  -L 127.0.0.1:48200:127.0.0.1:19115 operator@receiver.example
```

From the receiver host, or from an operator host with its own tunnel, use the
reader credential to inspect canonical progress. Substitute the local endpoint
and your owned credential path.

```sh
FABRIC_ENDPOINT=127.0.0.1:19115 \
  FABRIC_CREDENTIAL_FILE=/absolute/private/fabric/reader.key \
  fabric-query progress
```

Compare each host's `highest_record_id` and `canonical_through` with the matching
origin's receiver frontier. Then submit a [typed query](investigation.md) scoped
to the intended origins. Compare `coverage.snapshot`,
`coverage.canonical_frontier`, and `coverage.projection.frontiers` for each origin.
A complete result covers its requested source snapshot. It can still omit
records accepted only at a disconnected host. Check `coverage.observed_gaps`
and `coverage.truncated` alongside those frontiers.

The source identity is `(authority, origin, source ID)` across deployments.
A source ID by itself can repeat across hosts. Each collector's local projection
and the receiver's canonical projection may advance independently. A canonical
acknowledgment establishes custody. Query evidence comes from the projection
serving the requested snapshot.

## Resource pressure

Fabric Server bounds connections by the configured cap and the
[startup descriptor budget](collection.md#elastic-collector-memory).
It samples descriptors and cgroup v2 working-set bytes about every 100 ms.
Descriptor pressure starts at the spendable count or a resource error during
sampling. Memory pressure starts at the spendable limit for the working set
of the service cgroup or an ancestor. Missing cgroup limits or usage provide
no signal. The configured ceilings and request deadlines still apply.

During pressure, the server defers new analytical plans, queries, exact
projection-readiness checks, and background Parquet replay batches. It returns
a retryable error for plans and queries and reports projection evidence as
unavailable on a deferred readiness check. Work already admitted keeps its
lease through execution and response cleanup or completion of the projection
batch. Cancellation uses a separate authorized connection within the connection cap
and leaves the query slot occupied until cleanup. The server continues to accept
canonical custody and authenticated readback within the effective connection
cap. Once pressure clears, the Parquet projector resumes at its committed
checkpoint when its normal admission checks pass. In baseline SQLite mode, it
also waits for foreground canonical activity to leave a 25 ms quiet interval, as
described under Storage. Greptime-backed custody, including pending writes and
verification, continues under the existing backend contract.

## Storage, verification, and recovery

The SQLite mode stores canonical bytes in a synchronous transactional database.
Its Arrow/Parquet/DataFusion projection is rebuildable and has its own quota and
checkpoint. A failed analytical publication stops queries with an explicit error
while canonical admission and readback continue. Rebuild an incompatible or
corrupt projection from canonical history with the receiver stopped. Preserve the
canonical directory when rebuilding.

An engine-led alternative uses GreptimeDB 1.2.1 and an
explicit loopback `engine_endpoint`, such as `http://127.0.0.1:14600`. Require
synchronous raft-engine WAL writes, disable unused listeners and automatic history
expiry, and enforce the receiver group's memory budget. The engine must be private
and have one Fabric writer. Its first binding requires an empty canonical table;
subsequent starts verify the persisted authority and acknowledged source prefixes.
The HTTP connection is an internal receiver-to-engine link, not the node protocol.

Engine mode reserves IDs, identity and exact bytes in a durable control transaction
before submitting a bounded batch. A timeout retains that reservation. Recovery
retries the same bytes and IDs, verifies exact engine readback, then publishes the
source prefix and removes local pending payload bytes. A late retry cannot reuse
an ID for another payload. Point reads compare retained length and SHA256 digest;
queries reject missing rows in an acknowledged source prefix. The engine owns all
acknowledged raw history; the control database retains coordination metadata.
Back up both with the receiver and engine stopped. A control-only backup cannot
restore reclaimed history. Changing backends requires an explicit migration.

Enable forwarding with `reclaim_confirmed: false` first. Backfill existing custody,
compare original bytes and query results at fixed source prefixes, and verify
recovery before enabling reclamation. Turning reclamation off again retains newly
confirmed local payloads; reads of previously reclaimed payloads still require
canonical access. Keep that access during rollback. Removing forwarding after
reclamation is refused. Canonical history has no automatic expiry.

Use the [typed investigation interface](investigation.md) for source-fenced
answers and supporting evidence. Its metadata states coverage, schema identity,
projection lag, observed gaps, budgets and truncation. Temporal proximity and a
shared run UUID establish correlation, not causation.

The receiver's SQLite ledger uses a persistent rollback journal with EXTRA
synchronization. Quota accounting includes the retained journal and recovery
reserve. Baseline reads and writes share a fair admission queue and one SQLite
connection. The background projector uses nonblocking admission and connection
acquisition, and attempts replay after the canonical activity counter is idle
with no generation change for one 25 ms quiet interval. It rechecks activity
after each acquisition. A replay is bounded to 8,192 rows or 8 MiB; the projector
releases both storage guards before publishing rows to Parquet.

Continuous foreground canonical activity can keep the analytical projection
behind while the canonical ledger remains authoritative and original-byte
readback remains on the normal custody path, subject to its existing 500 ms
admission deadline. The projector catches up when it obtains a quiet interval;
there is no maximum projection-lag guarantee. A foreground call that starts
after the final idle observation may wait behind the single bounded replay that
has already started. Native engine reads use a separate read connection so an
engine write does not hold their application lock. The ledger quota bounds its
local files. Provision native engine data and WAL capacity separately when using
`engine_endpoint`.

## Fabric Server self-observability

For Fabric Server to export its own metrics, events, logs, and sampled traces,
configure a dedicated Spindle telemetry store and grant its origin access to the
canonical receiver. Set these environment variables on the Fabric Server process:

```sh
FABRIC_SELF_TELEMETRY_SOCKET=/data/fabrico11y/telemetry/spindle.sock
FABRIC_SELF_TELEMETRY_ORIGINS='telemetry-origin,other-node-telemetry-origin'
```

The socket must be on this host in a private owned directory. The origins list
must contain every telemetry origin routed to this receiver, using their
configured grant identifiers. Workload origins should be kept separate from
telemetry origins. The dedicated telemetry Spindle service has self-export
disabled and can forward through the same authenticated tunnel as another
Spindle origin. Keep server self-export diagnostics out of workload journal
sources to avoid collecting a second copy under a workload origin. For a server forwarding to itself through that service, the
origin guard excludes telemetry commits, their projected rows, and queries
that include a telemetry origin from the server's own measurements. These
operations remain available through the normal custody and query APIs.

The server reports workload commit and query counts and failures, projected
row counts and failures, the maximum committed workload projection lag when
a local projection snapshot is available, and the self-telemetry queue and
drop counts. Each one-minute report includes at most one completed commit and
one completed query trace, with corresponding duration gauges in nanoseconds.
A query has to name an explicit workload-only scope to be measured. Projection fault transitions produce an event and a redacted
log. Native engine mode omits the local Parquet projection lag metric.

A full emitter queue drops new samples before Spindle assigns record IDs.
Optional exporter configuration errors and delivery pressure are reported to
the local service log. The exporter does not retry in the server's request
handling or projection worker, and telemetry failure does not invalidate
canonical custody. The usual canonical retention and quota rules apply to
accepted telemetry records.

## Check a receipt at the canonical receiver

A Spindle receipt records local custody. Save the origin at submission and use
its exact receipt to check the committed analytical projection at the receiver.

```sh
fabric projection-ready --target canonical --authority "$FABRIC_AUTHORITY" \
  --origin "$SPINDLE_ORIGIN" --receipt receipt.json --wait 30s --json
```

Set the receiver address and private reader credential file with
`--server-endpoint` and `--reader-credential-file`, or use the existing custody
configuration defaults. Across hosts, use the local endpoint of an authenticated
tunnel. JSON distinguishes the per-origin custody frontier from the projection
frontier. Exit 0 requires a matching committed Parquet row. Exit 3 indicates
canonical custody with a projection still behind. Exit 4 indicates unavailable
evidence, including an unknown authority or origin, a receipt the receiver
cannot resolve, or a native engine backend without a separate Parquet witness.

## Conditional plan acceptance

A receiver may configure `decision_writers` entries with `writer`, `scope`,
`origin`, `producer`, and a private `credential_file`. Each scope has one
statically provisioned owner and allowed canonical origin/producer. Writer
credentials are distinct from reader and node credentials; neither of those
roles can accept a plan. Scope bindings persist in the canonical database and
startup rejects an incompatible reconfiguration. Removing a grant revokes
access but does not erase its binding or decisions. Provisioning policy changes
and ownership transfer need a separate protocol.

A version 1 `accept_plan` request carries a bounded JSON `body` string with the
pinned canonical authority, stable `command_id`, typed `scope`, optional
`expected_head`, `origin`, `source_id`, and exact `proposal_raw` v3 observation.
The proposal must be a canonical serialized v3 JSON log containing only the
`fabrico11y.colloquium.proposal.v1` field: its value is a JSON string with
`version: 1`, the same scope, and a lowercase 64-digit hexadecimal
`proposal_id`. The receiver checks the exact bytes against the identity, size
and SHA-256 held in its local committed canonical record, even when later
projection is pending. A proposal label or claimed identity does not grant
authority.

After authentication, the receiver checks the persisted owner and then an
existing command result before testing the current head. Identical request-body
bytes recover the original serialized decision only while the durable authority
and current scope owner, origin and producer still match; changing any byte under the
same scope, writer and command ID conflicts. A new request checks its expected
head and commits the decision, new head and saved result in one SQLite
transaction. Only a committed decision is acceptance; a lost response is
unknown until retried. Keep the exact body and ID in durable client storage
before sending. This command does not itself provide a durable relay.

At most 64 scopes and 4,096 decisions are retained. Reaching the limit refuses
new acceptance while existing results remain retryable; there is no automatic
eviction or epoch/floor protocol. Acceptance is a research decision, not
authorization for external execution, and its receipt does not assert
analytical projection visibility.

### Scoped plan reads and advisory hints

`fabric-query plan-page`, `subscribe-plan` and `poll-plan-hint` accept bounded
JSON on standard input and use the credential file for the scoped decision
writer. `plan-page` takes `scope`, an optional `cursor`, `limit` from 1 to 64
and `ttl_secs` from 1 to 900. A page continuation reads the same frozen
frontier. `subscribe-plan` takes `scope` and returns a subscription and the
frontier at registration. `poll-plan-hint` takes `scope` and that subscription.
Polling consumes a coalesced advisory boolean. A new bounded page read is
the source of durable decisions. Restart revokes the in-memory subscription.

`FabricQueryClient` selects direct loopback or the CLI before it sends each
of these operations. Errors leave delivery uncertain once a request may have
reached the server. These methods return typed cursor failures and make one
transport attempt. Callers should read the current decisions and establish a
new subscription when the previous one has been revoked.

### Projection segment transfer

A canonical Reader may request a version 1 segment ticket for an enrolled
origin, the current authority, a SHA-256 segment digest and a bounded half-open
byte range. The ticket declares permission to request that range for 60 seconds;
it does not establish that the segment exists or will remain available. Tickets
are bound to this receiver instance and become invalid when it restarts. The
expiry field is an opaque receiver-relative monotonic value, not a Unix time. Node
and decision-writer credentials cannot issue or redeem them. Native engine mode
does not offer this projection transfer.

A Reader redeems the ticket for a nonempty range of at most 16 KiB within its
scope. Each response is produced from bytes read during a complete bounded hash
verification of the current manifest segment; missing, changed, ambiguous or
corrupt artifacts are unavailable. A resumed request must present the ticket
again and is verified independently. Segments are rebuildable projection data;
a ticket and a successful transfer do not constitute canonical custody.
## Check a bounded receipt list

`fabric receipt-batch-ready --authority "$FABRIC_AUTHORITY" --origin "$SPINDLE_ORIGIN" --barrier 182 --receipts receipts.json --include-digest --json` reads a JSON array of Spindle receipts. The caller chooses the source barrier and a single request deadline. Results retain input order and identify ready, pending, missing, mismatched, or unavailable receipts. Optional SHA-256 values bind exact canonical observation bytes; they are not source-artifact digests. A ready result includes a complete projected-row check. Use the captured custody and projection frontiers to interpret partial progress. A successful command means a response was received, not that every item was ready.
