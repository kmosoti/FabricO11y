# FabricO11y Architecture

`FabricO11y` is a **headless-by-default, CLI-first Linux host, autonomous-agent, and application telemetry sensory plane** built in pure Rust (Edition 2024, Rust 1.100.1). It combines strictly bounded live Linux telemetry collection (`cgroups` v2, `/proc` PSI/swap/zram0, systemd unit hygiene, `inotify`/fd filesystem churn, optional GPU sysfs, versioned Spindle custody projection, and a local tagged-JSONL ingest socket) with an embedded pure-Rust converged storage and causal attribution engine rooted under `/data/fabrico11y`.

## 1. Crate & Authority Boundaries

Pure domain logic, schema contracts, statistical sketches, causal graph traversal, and formal admission arithmetic live in **Sans-I/O** crates (`admission-kernel`, `fabric-core`, `fabric-graph`, `fabric-corpus`, `fabric-colloquium`, `fabric-alert`, `fabric-ops`, `fabric-evidence`, `fabric-query-contract`). All Linux kernel probing, embedded disk/memory custody, DataFusion query execution, and CLI rendering are isolated in dedicated I/O crates (`fabric-store`, `fabric-collect`, `fabric-query`, `fabric-cli`, plus preserved custody/protocol crates `fabric`, `fabric-server`, and `fabric-mcp`). Downstream Rust integrators consume `fabric.cli.v1` JSON outputs and `fabric-query` over bounded subprocess pipes via the lightweight, headless [`fabric-client`](../fabric-client/Cargo.toml) crate without pulling in Arrow, DataFusion, or UI crates. Dependency boundaries are machine-verified by [`verification/architecture.toml`](../verification/architecture.toml) via `cargo xtask architecture`. Corpus representation selection is a bounded in-memory projection over caller-supplied handoffs and carries no expansion authority. A store integration fixture uses Corpus only as a development dependency to compare portable availability claims with independently checked local artifact reads.

```mermaid
flowchart TD
    subgraph SansIO["Sans-I/O Core & Formal Verification"]
        ALERT["fabric-alert (pure alert lifecycle)"]
        CP["fabric-corpus (research revision contracts)"]
        CC["fabric-colloquium (bounded causal contribution projection)"]
        OPS["fabric-ops (bounded operation lifecycles)"]
        EVID["fabric-evidence (bounded evidence contracts)"]
        QC["fabric-query-contract (portable query DTOs)"]
        QC --> OPS
        AK["admission-kernel (Verus / Charon / Aeneas)"]
        FC["fabric-core (Models, PathPolicy, Gorilla HotMetricRing, UnifiedQuerySpec, run/attempt and application result contracts, DDSketch, EWMA-MAD, Five Pillars, Arrow)"]
        FG["fabric-graph (CausalGraph, BFS lineage, ranked blame)"]
        FC --> AK
        FC --> EVID
        FG --> FC
    end

    subgraph StorageAndCollection["Embedded Storage & Linux Sensory Plane"]
        FS["fabric-store (redb OLTP/Graph, ZSTD Parquet, Janitor; re-exports HotMetricRing)"]
        COL["fabric-collect (Bounded mpsc try_send, cgroups v2, PSI/zram0, systemd, inotify/fd, Spindle bridge, SelfGuard)"]
        FS --> AK
        FS --> FC
        FS --> FG
        COL --> AK
        COL --> FC
        COL --> FG
        COL --> FS
        COL --> FAB
    end

    subgraph QueryAndCLI["Query Engine & Deterministic CLI"]
        FQ["fabric-query (Preserved Projection + DataFusion/Arrow Unified Engine)"]
        CLI["fabric-cli ('fabric' binary: query, custody, projection-ready)"]
        FQ --> FC
        FQ --> FG
        FQ --> FS
        FQ --> FAB
        CLI --> AK
        CLI --> FC
        CLI --> FG
        CLI --> FS
        CLI --> COL
        CLI --> FQ
        CLI --> FAB
    end

    subgraph HeadlessClient["Headless Typed Consumer Crate"]
        FCL["fabric-client (fabric.cli.v1 schemas, FabricClient, FabricQueryClient; no Arrow/UI deps)"]
        FCL --> QC
        FCL -. "subprocess (--json)" .-> CLI
        FCL -. "FABRIC_CREDENTIAL_FILE only" .-> FQBIN["fabric-query CLI"]
    end

    subgraph PreservedCustody["Preserved Canonical Custody & Protocol Crates"]
        FAB["fabric (SDK & Spindle local custody)"]
        SRV["fabric-server (Canonical TCP ledger & elastic analytical admission)"]
        MCP["fabric-mcp (Typed stdio / optional local HTTP)"]
        FAB --> AK
        FAB --> OPS
        FAB --> EVID
        FAB --> QC
        SRV --> FAB
        SRV --> FQ
        SRV --> AK
        MCP --> FAB
    end
```

The portable `fabric-query-contract` package owns query DTOs, decimal wire
codecs, validation and operation bindings. `fabric::query` re-exports those
same types and keeps its native credential and transport client. Consumers
of `fabric-client` can use `query_contract` with default features disabled;
that path does not activate the native transport. Optional `query-schema`
forwards to the contract package. Query responses still carry generic JSON
rows, which consumers decode as the documented row type for the operation.

The optional `local-http` feature adds a single-request HTTP/1 transport on a
private Unix socket to the same typed handlers. Its credential and Reader or
Writer role are chosen at process launch. The connection and work permits bound
request handling and response delivery; canonical query cancellation retains its
work charge until the blocking exchange exits. Unix peer credentials establish a
local UID boundary subject to the operating system's namespace, same-UID and
file-descriptor-passing semantics. No TCP listener or browser-origin grant is
created.

### MCP request scheduling

The stdio adapter uses the same credential-bound canonical exchanges as the CLI.
Each Reader process admits one work exchange at a time, including analytical,
evidence, live metrics and segment inspection requests. A separate Writer
process admits one acceptance exchange at a time. The adapter reserves a
separate exchange for cancellation and keeps the analytical slot occupied until
the blocking exchange ends. Status calls queue in the order they start waiting
for the single status worker, with a 16-request total limit and a shared
five-second queue and transport budget per request. See the [investigation guide](investigation.md) for tool
assignments and overload behavior.

```mermaid
flowchart LR
    Host["MCP stdio host"]
    Host -->|"capabilities, progress"| Status["Status · FIFO, 16 total"]
    Host -->|"query, plan, evidence, live metrics, segment inspection"| Work["Reader work · one active"]
    Writer["Writer host"] -->|"plan acceptance"| WriterWork["Writer work · one active"]
    WriterWork --> Canonical
    Host -->|"cancel or cancellation notification"| Cancel["Cancellation · one active"]
    Status --> Canonical["Authenticated canonical receiver"]
    Work --> Canonical
    Cancel --> Canonical
```

The independent [`fabric-corpus` contract](corpus-contract.md) defines research revision identities and attributed claims without a collector, transport, or storage dependency. Its bounded as-of view freezes explicit revision and relation membership and attributed conjunctive support groups. It retains missing selections, dissent and other relation claims; a group resolves only when its conclusion, every premise and each exact support edge are present. Resolution is not an entailment or custody claim. A bounded selected-relation projection groups attributed backlinks by object and reports endpoint and relation missingness. A bounded, pure lexical rebuild derives directed adjacent-token counts and revision provenance from selected text; missing selections remain explicit. A frozen citation context rechecks supplied passage bytes against selected revision source claims while preserving the view and its dissent. Bounded reconciliation analyzes explicitly selected same-object heads and rejects incomplete ancestry or an inexact merge. A portable-view differential compares explicitly selected dependencies and reports unresolved selection without claiming chronology or authority. Its bounded applicability projection evaluates explicitly declared dependency alternatives over two frozen views. Unresolved cycles remain unknown unless a grounded alternative settles the result. Prior-failure claims cite a separate frozen basis and only report a matching selected observation as evidence-referenced.

`fabric corpus diff` exposes the selected dependency differential for two caller-supplied portable view files. The caller must provide the expected SHA-256 for each exact file; the CLI rejects a symlink at the input path's final component, requires the opened file to be regular, and reads at most the portable-view byte limit. At least one bounded revision, relation or conclusion-plus-attribution group selector is required. JSON reports both verified digest claims, each selected dependency state, and `unchanged`, `stale` or `unknown`. These labels do not infer chronology, authority, custody or deletion from omitted membership.

Canonical plan acceptance uses a separately provisioned decision-writer grant.
The local SQLite transaction checks its persisted scope owner, recovers an
identical committed command before checking the head, and commits the decision,
head and exact result together. Proposal identity is checked against the local
committed canonical record, independently of later analytical projection.
Stored decisions do not authorize external execution.

A scope owner may read bounded pages of its canonical decisions. The first
request freezes the committed per-scope frontier; continuation tokens bind that
frontier and its row count, position, authority, owner, scope, expiry, and a
persisted revocation epoch. Each request rechecks the provisioned owner. Pages
contain at most 64 decisions, and token lifetimes are at most 900 seconds.
Tokens are signed, not encrypted; clients treat them as opaque and must not put
secrets in them. Expiration uses the receiver wall clock and can be affected by
clock adjustments. The owner can revoke outstanding cursors and hints by
incrementing the durable scope epoch. Expiry, revocation, invalid tokens and
loss of a row in an issued snapshot have distinct outcomes. There is no history
reclaimer or claim that a fresh snapshot detects earlier loss. The separate
query cursor key and profile are unchanged.

Subscriptions are advisory, in-memory, and limited to 32 per receiver for at
most 900 seconds. Creation returns the current frontier, and commits coalesce
into one pending bit per subscription. Polling does not wait. After a restart
or dropped hint, the owner resubscribes and replays canonical pages; hints are
never evidence of custody or a substitute for reading decisions.

### Scoped evidence issuance

The issuer qualification profile places typed corpus and review records in the
canonical receiver's exclusive local SQLite ledger. It accepts native TCP
exchanges over the existing mutual handshake with a distinct credential per
principal. Each grant binds one principal, scope, credential generation and
operation permissions. Review attribution comes from the owner's provision.
Startup checks that the enrolled credentials fit within the handshake proof
limit before opening the issuer ledger.

```mermaid
flowchart LR
    Peer["Issuer principal"] -->|Mutual handshake and typed request| Receiver["Canonical receiver"]
    Owner["Owner provision"] -->|Scope, grants and roster versions| Receiver
    Receiver -->|Serialized write or authorized exact read| DB["Exclusive local SQLite ledger"]
    DB -->|Recompute digest over original bytes| Raw["Retained raw custody"]
    DB -->|Verify allocated identity| Reserve["Raw custody reserve"]
    DB -->|Scope ordinal and receipt| Receiver
    Receiver -->|Checked readback| Handoff["Portable review handoff"]
```

A new command checks its expected scope frontier, resolves the original
retained canonical source and atomically stores the typed record, next ordinal
and receipt. The read permission authorizes exact lookups and receipt recovery.
An authorized exact retry recovers the committed receipt before checking the
proposed frontier. Revocation leaves committed records unchanged. A newer
credential generation for the same stable principal can recover its earlier
receipt when the current grant permits the command and disclosure.

Owner-provisioned roster versions share the scope's ordinal sequence. An
initial snapshot and its supplement carry distinct reporting cutoffs and
preserve the declared population. The review handoff checks each selected
record against the currently authorized receiver and preserves the selected
historical decision and unresolved objections. Portable corpus and review
projections remain standalone claims until checked against issuer custody.

The qualification profile verifies a physically allocated sidecar before new
issuance. A staged native raw transaction can spend the reserve if ordinary
available capacity falls below the observed commit floor. Exact receipt
recovery and readback remain available after reserve loss when SQLite remains
readable. Reopening an existing projection syncs its validated manifest and
directory entry using the manifest's existing allocated file. New issuance
requires the original reserve identity. A reported SQLite rollback failure
fences the canonical owner connection until restart. Production startup remains
issuer-disabled while pressure, physical rollback and recovery bounds are
qualified.

The independent `fabric-colloquium` crate projects bounded contribution and
proposal state without I/O or runtime dependencies. Its distinct actor,
principal and team IDs are attribution claims, not authenticated authority.
Causal parents must be admitted first. A proposal supersedes directly cited
proposal heads; concurrent siblings remain discoverable, and custom kinds have
no implicit protocol behavior. The projection rejects excess records, parents
or heads without mutation. An optional `ReviewSession` seals caller-selected
sets of admitted IDs; later arrivals enter a view only after explicit reopening,
which retains prior boundaries. Reopening requires the same protocol limits and
an exact extension of all previously admitted records; reused IDs with changed
content are rejected. A capped total-input or reopening budget leaves the
session unresolved and creates no decision. The profile imposes no rounds or
turn order. It does not provide durable admission, acceptance, authorization
or execution authority. Callers bound decoding and staging before constructing
contributions.

### Runtime-neutral operation lifecycles

`fabric-ops` defines five typed call shapes without a transport or runtime
dependency. Adapters supply peer identity and locality assertions and a local
monotonic millisecond clock; local and wire durations default to 10 seconds
and cannot exceed 30 seconds. A wire remaining-time budget is capped separately
from the local deadline. Each transition either returns a fixed-capacity effect
batch and commits its state, or returns an error with state unchanged. Message
counts and effects are bounded; adapters enforce payload byte limits. This
kernel does not authenticate peers or deliver effects. A bounded static registry
validates independent protocol and operation versions before returning a typed
handler token. Registry metadata conveys no authority; adapters retain request
and response types and choose their own transport and compatibility policy.
The `fabric::query` adapter binds its seven v1 operations to its existing query
DTOs, without changing their wire representation. An additive authenticated
canonical query command carries an operation version separately from the
existing request body; reader authorization and version checking precede
query preparation and resource reservation. Legacy query remains supported. The architecture check also
checks explicit native x86-64 and wasm32 normal/build dependency allowlists for
`fabric-ops`, `fabric-colloquium`, and `fabric-corpus`.
Batch construction is atomic with the in-memory transition; an adapter owns
any external delivery or durable transaction semantics. The public
`VerifiedPeer` constructor checks shape only: the value is an adapter
assertion, not evidence of authentication or authorization by itself.

Spindle's deployed Unix listener retains private evidence from `SO_PEERCRED`
only after the accepted socket's UID matches the server's UID; both remote-read
preparation and local request handling require that evidence. This is a local
OS UID in the server's user-namespace view, not a named application principal
or an effective authority. Same-UID processes share this boundary. Socket FD
handoff or a local proxy can allow a different process to send on the connected
socket, so the captured credentials do not identify every later sender. This
fact is not forwarded as authenticated application identity, and Spindle's
separate outbound canonical credential does not authenticate the local caller.
Policy-at-commit and broader authorization remain separate work.

The canonical TCP server maps a verified credential proof to the configured
reader, node-origin or decision-writer scope, then checks the request MAC before minting a
private grant for dispatch. The grant carries that scope and the server's
canonical authority; request fields cannot supply either. The grant establishes
credential possession under the configured scope, not a human or application
principal or the locality of a caller behind a proxy. It is not a substitute
for commit-time policy and authority revalidation.

```mermaid
flowchart LR
    Wire["Transport input"] --> Adapter["Authenticate and bound input"]
    Adapter --> Context["Local peer and deadline"]
    Context --> Session["Typed lifecycle transition"]
    Session --> Batch["Bounded effect batch"]
    Batch --> Adapter
```

Canonical application readback uses an independently provisioned reader grant.
An additive exact-receipt request binds the expected authority, origin, source
ID, and observation identity in one authenticated response. The batch owner
reconstructs its immutable application digest before exposing a result or
recording its first local verified-read observation; parent selection comes
from the verified child and is confined to the same outbox. Reader origin grants
are not per-parent authorization, and this observation is distinct from
analytical projection visibility.

### Bounded multi-objective frontier

`fabric-evidence::frontier` projects up to 128 attempt rows against an explicit
profile of at most 16 ordered objectives. Each profile names the dataset, cohort,
and frozen cutoff by immutable reference; all axes share evaluator and
configuration and each axis names its objective, direction, unit and aggregation.
Only feasible, complete rows with the same profile participate. Invalid,
incomplete and incomparable rows and their evidence references are retained.
Strict Pareto dominance compares reported integer values directly; equal vectors
remain on the frontier and the minimum row ID identifies a dominator. Inexact
values remain attributed measurements, and the projection does not authenticate
references or establish feasibility, correctness, or authority. Inputs are
preflight bounded and malformed widths and duplicate row IDs are rejected.

The bounded `fabric-core::retention` pressure planner evaluates caller-supplied
snapshots and returns a plan; it does not verify archive evidence, reserve space,
or perform eviction or other I/O.

The opt-in `fabric-store::retention_preview` adapter uses an existing shared
maintenance lock to inspect a bounded set of caller-classified local
partitions. Each candidate must account for every visible file and match its
expected length and SHA-256. A protected file, active dependency, missing
mapping, or pending publication excludes the entire partition. The preview
returns a candidate for consideration or reports backpressure under the
caller's pressure budget. Archive authority and the mapping from protected
evidence identities to partitions require their own policy.

### Protected Retention Fixture

A test-only executor handles one sealed partition with a single exact artifact
up to 16 MiB. The controller maps its full physical identity and supplies the
active holds for that generation. The fixture archive retains an immutable
version on a distinct disposable filesystem. A separate process restores that
version with the current authority, manifest and artifact digests.

The executor holds the controller and archive owner locks, then takes the
source maintenance lock. It checks the current mapping, holds, source bytes,
pending publications and archive readback. Before unlink, it syncs the complete
pending audit record. After syncing the source directory, it publishes that
record as one structured gap. Recovery with the original source still present
requires current authorization. Recovery with a confirmed absence can publish
the earlier gap while a new hold is active.

The [retention decision](../knowledge/decisions/D-0411-protected-retention-fixture.md)
describes the recovery obligations and their TLA+ model. The fixture has no
production entrypoint.

### Pure alert lifecycle

`fabric-alert` is a Sans-I/O, single-instance threshold reducer with a
fixed rule and revision, normalized integer profile and source identity. Inputs
carry an injected evaluation time, source frontier and explicit evidence and
coverage or a typed missingness reason. Inclusive trigger and recovery thresholds
use distinct hysteresis boundaries. Firing and recovery holds require continuous
covered observations; gaps and missing inputs reset holds without resolving a
firing alert. Later missingness may use the same source frontier, while a new
covered observation must advance it. Duplicate inputs are idempotent; conflicting
replay and older time or frontier are rejected before mutation. These are
caller-supplied claims, not event-time watermarks, custody or authorization.
Scheduling, configuration, durable state and notification remain separate.

### Opt-in alert inbox polling

`Server::open_with_alert_inbox` accepts one already-open journal owner shared
with its in-process producer, and explicit alert-only credentials bound to
principals and that provision. The ordinary `Server::open` does not enable
polling. A page freezes the event frontier; work state is sampled per page.
A nonblocking owner lock refuses contention. Cursors are authenticated with a
server-only, process-lifetime key, expire after five minutes, and cannot be
resumed after server restart. An authenticated reader can resume after an
explicit last-read checkpoint containing its ordinal, event ID and digest of
the exact stored receipt. A missing or mismatched checkpoint returns a
scope-neutral resume gap; a verified checkpoint fixes a new frontier. An
anchor alone cannot detect a rollback to a backup that still contains that
anchor, or prove that no later event was lost. Without a retained checkpoint,
the consumer must start a new bounded poll and reconcile. This interface does
not provide a multi-process journal reader or an independently anchored backup
continuity guarantee.

```mermaid
flowchart LR
    Consumer[Alert reader] -->|dedicated credential and page request| Server[Opt-in canonical server]
    Producer[In-process producer] --> Owner[Shared journal owner]
    Server -->|nonblocking bounded read| Owner
    Owner --> Journal[(Alert journal)]
```

### Local alert journal

The explicitly opened `fabric_server::alert_journal::AlertJournal` provisions
one authority, scope, rule revision, instance and source profile per
disk-backed SQLite directory. A single process owns the journal. Each new
evaluation compares the expected version and restores the reducer against
the provisioned rule. One transaction writes the next checkpoint and
immutable event receipt. A lifecycle change adds a stable notification
intent to that event and a local work row in the same commit. Exact historical
retries return the stored receipt, and conflicts or refusals leave the
checkpoint and source frontier intact.

A provision selects up to 4,096 events. The database file is capped at 32 MiB,
with filesystem space also needed for the rollback journal and owner lock.
The local API records the caller's evidence and coverage claims. Operator
authorization, evidence readback and delivery require their own integration.

The work table provides a one-shot local reservation for newly recorded
intents. At most one lease is active per journal, for at most five minutes.
Its opaque token is bound to the open journal session and its durable fence;
the deadline is a process-local monotonic `Instant`, not persisted time.
State inspection reports the persisted state. Claim and abandon operations
observe expiration; an expired or abandoned lease becomes uncertain. On
reopen, an interrupted lease also becomes uncertain. No automatic retry,
reclaim or delivery confirmation follows. Historical receipt-only intents
remain `LegacyUnmanaged` after the transactional schema migration.

The local journal can return up to 64 ordered entries per page for its
provisioned authority and scope. The first page fixes a version frontier;
later pages use the same frontier across appends and reopening. A page checks
stored version order, evaluation and receipt consistency, and event identity.
Keep the local position with its original journal. Its checks do not
authenticate the history or re-evaluate lifecycle decisions.

The optional loopback receiver can serve an existing journal through the
same exclusive journal owner. A dedicated credential grants one named reader
access to the journal's authority and provision. Both the CLI and optional
MCP stdio reader consume bounded pages and can resume from a verified receipt.
The CLI persists its checkpoint after output flush. An interrupted invocation
can replay immutable event IDs. The MCP caller persists its own receipt anchor.
A missing or changed anchor returns a gap. See [local alert readers](settings.md#local-alert-readers)
for provisioning and the trusted local endpoint requirement.

```mermaid
flowchart LR
    EVAL["Provisioned scope and evaluation"] --> CHECK["Expected version and exact replay"]
    CHECK --> REDUCE["Pure alert lifecycle"]
    REDUCE --> COMMIT["SQLite checkpoint and immutable event"]
    COMMIT --> INTENT["Transition intent and queued local work"]
    INTENT --> LEASE["One-shot local lease"]
    LEASE --> UNCERTAIN["Uncertain after expiry, abandon or reopen"]
    COMMIT --> READ["Ordered local pages at a fixed version"]
    READ --> INBOX["Optional grant-bound local inbox"]
    INBOX --> CLI["CLI checkpoint after output flush"]
    INBOX --> MCP["MCP caller receipt anchor"]
```

### Frozen experiment snapshots

`fabric-evidence::snapshot` keeps a bounded case roster, named cutoff and
validated evaluator/configuration digest claims with one known or explicitly
unknown outcome per case. Supplementary snapshots identify their parent and a
distinct boundary. Comparisons require the same roster, unit, aggregation and
references, preserve missingness and exactness, and report observed numeric
differences only. This in-memory contract does not establish custody, cutoff
time ordering, corpus membership or statistical significance. Adapters must
bound input and reject duplicate keys before constructing sets and maps. A
separate `fabric.snapshot.v1` application payload carries at most 16 ordered
case references and must also fit the application-result 4 KiB and shape
limits. Parent and case digests are claims until authenticated readback; the
pure codec checks same-source cutoff ordinals without comparing clocks. The
batch adapter can authenticate the root, its known case references and one
optional parent boundary against its owner outbox and canonical reader before
returning a summary. It shares one deadline across the reads, rejects deeper
parent chains and retains unknown cases.

A policy-protected batch outbox loads trusted owner configuration before any
replay and binds its policy digest and expected origin in a distinct schema
version. A changed policy holds pending frames; an ordinary open cannot replay
that store. Protected application envelopes carry only permitted captured
bytes, their digest and policy provenance. This boundary applies to that batch
ingress; direct Spindle, ordinary batch and other collectors are separate.

### Application result envelope

`fabric-evidence` defines a bounded application-result envelope (also re-exported
through `fabric-core`) without changing
v2 or v3 custody. It carries a report UUID scoped by producer and origin,
an optional same-scope parent UUID, a versioned schema, producer completion
clock provenance, and distinct SHA-256 claims for original artifact bytes and
canonical application payload bytes. Scope is a label until an adapter qualifies
it; parent lookup and authorization are separate responsibilities. Source-byte
verification also canonicalizes the artifact and checks it against the payload.

The current `fabric.application-json.v1` profile accepts a JSON object up to
4 KiB, with at most 1,024 values, 64 members per container, 256-byte keys and
depth 8. It rejects duplicate decoded keys, floating point, exponent notation,
negative zero, and integers outside i64/u64. It sorts UTF-8 keys and emits
compact UTF-8 JSON without Unicode normalization; it is not JCS. The envelope
is limited to 16 KiB. A future adapter may use a nested object in v3 `JsonLog`,
but must enforce the actual frame and admission limits before staging. The
current `BatchClient` supports terminal agent/tool records only. No envelope
or application digest is a custody receipt or digest of the enclosing frame.

```mermaid
flowchart LR
    Source["Original application JSON"] --> Canon["Bounded canonical payload"]
    Source --> SourceHash["Original artifact digest"]
    Canon --> AppHash["Application payload digest"]
    Canon --> Envelope["Scoped result envelope"]
    SourceHash --> Envelope
    AppHash --> Envelope
    Envelope -. "Future adapter" .-> Custody["v3 custody frame and receipt"]
```

### Headless Consumer Client (`fabric-client`)

`fabric-client` isolates downstream Rust callers from Arrow, DataFusion, UI rendering crates, and direct storage locks:

- **Optional runtime feature (`default = ["cli"]`):** Callers can disable default features (`default-features = false`) for pure `serde` schema deserialization (`fabric.cli.v1`), or use `FabricClient` and `FabricQueryClient` asynchronously under `tokio`.
- **Credential-file-only reader auth (`FabricQueryClient`):** Rejects missing, empty, oversized (`> 4096 B`), or symlinked credential files before spawning `fabric-query`, injects `FABRIC_CREDENTIAL_FILE` and `FABRIC_ENDPOINT`, explicitly clears `FABRIC_CREDENTIAL` via `env_remove`, enables `kill_on_drop(true)` on every subprocess, and redacts any credential bytes from error output.

### Optional frontend boundary

The separate frontend workspace contains the transport-free `fabric-app-core`
reducer and an explicitly selected `fabric-ui-dom` browser renderer. The
separately packaged native gateway accepts only bounded run-list and run-summary
queries on a private Unix socket. Its owner-provisioned authority and source
scope constrain the authenticated canonical query client. On Host or Origin
denial, the gateway discards a valid bounded request body within the existing
connection deadline and returns 403 without invoking that client. A responsive
layout is present. Mobile behavior remains unqualified.

M1 targets a shared SolidJS and Tailwind CSS Evidence desk for web, PWA and
Tauri desktop. TypeScript views consume the Rust reducer through Wasm. The
browser uses the existing gateway. The desktop adapter invokes a scoped Rust
command with credentials held on the native side. Develop release preflight
builds SolidJS web and PWA archives and runs browser smoke against the extracted
web archive. The optional frontend checks also exercise the legacy Leptos
browser renderer through Trunk. The following diagram shows the packaging and
authority boundaries.

```mermaid
flowchart LR
    SETUP["Opt-in PWA setup"] -->|"explicit browser registration"| CACHE["Verified public assets"]
    CACHE --> DOM["Evidence desk · shared static views"]
    DESKTOP["Opt-in Tauri workspace"] --> DOM
    DOM --> CORE["Wasm · typed Rust reducer and pinned snapshot"]
    DOM -->|"desktop adapter"| IPC["Tauri · scoped native query"]
    IPC -->|"authenticated loopback"| CANONICAL
    DOM -->|"browser adapter · same-origin HTTPS"| PROXY["Owner-managed proxy and authenticated holder"]
    PROXY -->|"private Unix socket; same UID"| GATEWAY["Scoped read gateway"]
    GATEWAY -->|"authenticated loopback"| CANONICAL["Canonical query service"]
```

The [desktop workspace](../frontend/desktop/README.md) embeds the same views and
Wasm reducer. Its local main window can invoke one read command. The command
uses the shared query policy and the typed client with a private native
credential. One slot limits query execution and a separate slot covers the
entire blocking credential read.

The proxy and holder authentication are separately provisioned: the Unix
socket trusts all processes with the gateway UID. Browser-supplied authority
and scope are not grants. The gateway does not itself establish a browser
session, and closing a connection does not establish that backend query work
has stopped. The separately assembled PWA shell registers a service worker
from an explicit setup action. Its scoped worker verifies and caches public
assets for one generation. Application queries flow through the owner-managed
proxy. The optional [PWA archive](../frontend/pwa/README.md) has separate
checksums in develop preflight. Installed mobile profiles, browser-managed quota,
desktop release packages, and the external holder-authenticated deployment require further
qualification. See the [public shell decision](../knowledge/decisions/D-0307-opt-in-public-shell.md).

`cargo xtask architecture` checks locked root dependencies and the headless
runtime and build graph, and reads locked offline metadata for each optional
workspace to enforce its direct dependency and default-member boundaries. The
metadata check neither builds nor qualifies an optional artifact. See the
[frontend decision](../knowledge/decisions/D-0192-optional-frontend.md) and
[private gateway decision](../knowledge/decisions/D-0305-private-browser-gateway.md).

## 2. Converged Telemetry Engine & Self-Preservation Pipeline

All collection and query execution obeys hard self-preservation limits:

- **Zero `/tmp` or `/dev/shm` usage:** Enforced statically in `fabric-core::paths::validate_non_tmp_path`, CI scripts, and `fabric doctor --json`.
- **Single local storage tree (`/data/fabrico11y`):**
  - `state/catalog.redb` + `state/live_state.json`: live entity registry, adjacency tables (`adj_out`/`adj_in`), unit hygiene records, watermarks (including `spindle_watermark_id`, persisted strictly **after** all OLAP Parquet domain flushes succeed), and recent anomalies.
  - `HotMetricRing` (in RAM, Sans-I/O in `fabric-core`): strictly capped at `32 MiB` with modular `wrapping` Gorilla delta-of-delta + XOR compression (preserving `labels_json`), buffer rollback on failed flush, and 60s Parquet flushes.
  - `olap/{metrics,logs,traces,fs_events,edges}/dt=YYYY-MM-DD/*.parquet`: ZSTD-compressed Arrow/Parquet partitions bounded by `RetentionJanitor` (`4 GiB` default cap, >7d downsampling).
- **Finite worker-event replay archive (`fabric-store::worker_capture`):** A caller supplies an ordered finite transcript of segment and terminal attempts with exact-byte claims. The versioned `FWCA` v1 file is limited to `4 MiB`, `1,024` attempts, and `1 MiB` per event. Replay reopens one regular file without following symlinks, checks the caller-supplied expected physical digest and worker scope, then feeds attempts in order to the pure `WorkerSegmentVerifier`. It returns per-attempt outcomes and the verifier's completeness state; missing, malformed, unsupported-version, over-limit, digest, scope, and storage failures return typed errors without a completion result. Writes atomically replace the caller-selected filename, so callers must supply a dedicated caller-controlled archive directory. This finite local replay file is separate from the default telemetry storage tree: it does not capture a live stream, authenticate a producer, reserve space, establish custody, or act as a worker checkpoint.

```mermaid
flowchart LR
    CALLER["Caller-supplied ordered attempts + per-event exact-byte claims"] --> WRITE["fabric-store::worker_capture::write_archive"]
    WRITE -->|"FWCA v1 · atomic file replacement"| FILE["Dedicated caller-controlled directory"]
    EXPECTED["Independently retained expected physical digest + scope"] --> REPLAY["replay_archive"]
    FILE --> REPLAY
    REPLAY --> PURE["Pure WorkerSegmentVerifier"]
    PURE --> RESULT["Ordered outcomes + completeness, or typed refusal"]
```

- **Incremental worker-event capture:** A caller can create a fresh job-and-epoch directory under an exclusively controlled parent and submit bounded events one at a time. The byte budget counts encoded file contents, not allocated filesystem blocks, inode overhead, or a shared quota. Each accepted event is an immutable one-attempt `FWCA` v1 file, published without replacement after file sync and followed by directory sync. An accepted terminal is final; replay rejects any later file even if it duplicates an earlier event. The writer permanently refuses further events after a budget, validation or storage failure; it cannot resume an existing directory. Replay uses independently retained ordered receipts and scope, reopens the pinned directory, rejects missing, extra, reordered, foreign or altered entries, and feeds the same pure verifier. A missing terminal stays incomplete. Exclusive directory control is a caller assumption; the local capture does not authenticate a sender, establish custody, or acknowledge transport delivery.

- **Bounded staged Parquet compaction:** `fabric-store` writes a replacement to a new
  staging inode before changing validated inputs. The compaction output cap is
  `64 MiB`; it applies to the serialized replacement file, including its footer.
  Before writing, Linux `fallocate` requests allocation on that same inode for
  the cap. This applies to compaction; uncapped non-compaction staging is
  unchanged. After serialization, the store truncates the file to its actual
  length, calls `sync_all`, checks the device, inode and length, then follows the
  existing durable replace-intent and atomic promotion path. If allocation is
  unsupported or fails, the typed refusal aborts and cleans up staging before
  touching the old partition files. An oversized output is likewise not
  published; compaction may retry with a smaller input group. On an allocation
  refusal, `RetentionJanitor` returns an error and defers quota eviction for
  the entire pass. Any atomic replacements already completed in that pass
  remain in place; unrelated maintenance errors keep the existing eviction
  policy. A later pass can still evict older files under that policy. This cap
  bounds one replacement output, not input files, peak old-plus-new usage, total
  partition or retention usage, or process-wide storage. `fallocate` support
  and guarantees depend on the filesystem and storage stack; copy-on-write,
  thin-provisioned, networked or other layered storage can have different
  allocation semantics. Actual disk-exhaustion behavior and archive audit or
  restore qualification are not established here. Retention and eviction
  policy remain separate.
- **Resource confinement (`fabrico11y.slice`):** `MemoryHigh=256M`, `MemoryMax=512M`, `CPUQuota=15%`, `IOWeight=30`, `TasksMax=64`, plus a `200 MiB` RSS self-shedding watchdog inside `fabric-collect`. The collector derives an [elastic hot cache budget](collection.md#elastic-collector-memory) from cgroup v2 and returns optional cache capacity on pressure. The staging and custody paths retain their existing charge and recovery contracts.
- **Receiver resource leases:** Spindle and Fabric Server derive connection capacity from the process descriptor limit. Fabric Server samples memory and descriptor pressure to defer fresh analytical work. Active leases keep their charge through cleanup, and canonical custody and readback use the normal connection and storage paths. See [receiver resource pressure](canonical-custody.md#resource-pressure).
- **Formal proofs & fuzzing (`proofs/`, `fuzz/`):** Verus + Charon/Aeneas Lean 4 (`ExtractedAdmission.lean`), standalone Lean 4 (`Telemetry.lean`), Z3 `QF_BV` SMT (`TelemetrySmt.smt2`), and 8 `cargo-fuzz` targets (`gorilla_ring_roundtrip`, `unified_query_and_ipc`, `causal_graph_and_wire`, plus 5 core custody targets).

```mermaid
flowchart LR
    K["Kernel Sources (cgroups v2, /proc PSI, zram0, /proc/pid/fd)"] -->|"try_send (drop-with-counter)"| Q["Bounded mpsc Queues"]
    S["Systemd & FS Sources (transient units, inotify, /tmp, ~/.cache, /data/tmp)"] -->|"try_send (drop-with-counter)"| Q
    I["Local Ingest & Custody (Spindle custody poll + ingest.sock)"] -->|"bounded enqueue + backpressure"| Q

    Q --> PIPE["Daemon Collector Loop + SelfGuard (< 200 MiB Watchdog)"]
    PIPE --> EV["Five Pillars + DDSketch + EwmaMadDetector + CausalGraph"]
    PIPE -->|"Optional host summaries; bounded queue"| HOSTEX["Host exporter"]
    HOSTEX -->|"Local custody; then configured forwarding"| SPHOST["Spindle"]
    SPHOST -->|"Origin-scoped fleet evidence"| AUTH["Fabric Server canonical authority"]

    EV --> RING["HotMetricRing (<= 32 MiB Sans-I/O Gorilla Ring)"]
    EV --> REDB["CatalogStore (redb + live_state.json + daemon.sock)"]
    RING -->|"60s Flush / Atomic Staging"| PQ["ZSTD Parquet Partitions (/data/fabrico11y/olap)"]
    PQ -->|"advance spindle_watermark_id post-flush"| REDB
    PQ --> JAN["RetentionJanitor (<= 4 GiB Cap + 7d Downsample)"]

    REDB --> QENG["fabric-query Unified Engine (DataFusion 64 MiB Pool)"]
    RING --> QENG
    PQ --> QENG
    REDB --> GRAPH["fabric-graph Lineage & Blame"]

    QENG -->|"snapshot / query / drift / doctor"| OUT["fabric CLI (--json | --arrow | --table)"]
    GRAPH -->|"lineage / blame"| OUT
    REDB -->|"custody status + server progress"| CUST["fabric custody (--json | --arrow | --table)"]
    I -->|"origin-qualified exact custody record"| READY["fabric projection-ready --json"]
    REDB -->|"origin-bound committed frontier"| READY
    PQ -->|"guarded full-row read and receipt provenance"| READY
```

When the local live metric cursor is enabled and the configured collector tick
exceeds one second, a separate skipped-tick Spindle poll shares the same
serialized projection path. Backpressure defers these polls until a normal tick
services the existing flush and retention paths. This does not change the host
collection cadence or turn the cursor into a custody frontier.

The local projection binds its Spindle origin before staging a contiguous prefix.
New metrics, logs, and traces carry internal receipt provenance in Parquet. The
public query schema omits this field. Compaction retains raw provenance and metric
rollups discard it. The readiness check reads the catalog and the queryable raw
row within one deadline. Results describe that observation at the time of the
read. Retention can subsequently remove the evidence.

The opt-in host exporter reuses the local snapshot. A full export queue can drop
new batches without blocking collection. Local projection advances over exported
copies for the configured node because its existing observations already cover
those host signals.

A canonical receipt check authenticates a reader and binds the expected authority and
origin. The receiver reports custody and analytical frontiers separately.

```mermaid
flowchart LR
    CLI["fabric projection-ready --target canonical"] -->|"reader credential and expected authority"| API["Fabric Server"]
    API -->|"exact origin, source ID, and observation identity"| LEDGER["Canonical custody"]
    API -->|"same origin and committed source frontier"| PROJ["Canonical Parquet manifest"]
    PROJ -->|"verified full query row"| API
```

The canonical probe reuses the bounded analytical worker. It confirms the full
projected row from the committed Parquet segment within the request budget. Native
engine mode reports unavailable when it has no independent Parquet witness.

`receipt-batch-ready` takes one authorized origin, authority, explicit source
barrier and at most 256 receipt identities. The receiver captures custody once
and holds the projection mutex over one manifest read and its bounded segment
inspection; these are independently observed frontiers, not a cross-request
snapshot or a promise of historical retention. It checks custody identity and
the complete projected row for each requested item. One request spends at most
4 MiB of canonical row bytes and reserves at most 64 MiB and 32,768 rows of
projection segments; guarded Parquet limits also apply. Segment evidence is
verified once per touched segment. Deadline, count and byte exhaustion leave
individual outcomes unavailable. Deadline checks occur around I/O and between guarded decoder validation stages;
individual footer, page and Arrow operations are not preemptible mid-call. Rows beyond the
caller's barrier are not looked up. The lock is held for this inspection; this can delay
projection work for other origins. Native engine mode remains unavailable.

### Local ingest and versioned observation boundary

The local Unix `ingest.sock` listener reads bounded newline-delimited JSON. Its
custom direct records are tagged `metric`, `log`, or `trace` and use the Rust
`MetricPoint`, `LogRecord`, and `TraceSpanRecord` fields. This is a Fabric-local
JSONL shape, not OTLP JSON, OTLP/HTTP, or OTLP/gRPC. Direct metrics carry one
scalar value and one millisecond timestamp; logs carry a string message and one
timestamp; traces carry one timestamp and duration plus trace/span/optional
parent IDs. Versioned nanosecond timestamps are projected by truncating to
milliseconds, and nanosecond durations are converted to floating-point
milliseconds; the shared rows do not preserve nanosecond precision. The records have `host`, `slice`, `unit`, `source`, and JSON attribute
strings, not OTLP resource or instrumentation-scope objects. They do not encode
metric histograms, exponential histograms, summaries, exemplars, temporality or
start timestamps; log bodies/observed timestamps and severity numbers; or trace
start/end timestamps, events, links, OTLP status code/message pairs, or
instrumentation-scope/resource attributes.

The separate versioned `fabric::observation` wire format has immutable v2,
context-bearing v3, trace-only v4, and metric-only v5 envelopes. The Spindle
custody projection decodes all four and maps them into the shared local metric,
log, and trace rows; the raw Spindle record remains the custody evidence. V5
nested labels are projected only for a committed Spindle record, whose custody
path performs generation-scoped series accounting. Spindle and the canonical
receiver apply separate bounded series-admission limits. Projection reads a bounded
record prefix within its 250 ms poll budget. Direct ingest rejects a v5
frame and rejects a direct metric that claims v5 Spindle provenance, since a
JSON line alone does not establish that custody. V2/v3 data variants and v4
trace observations map to the same narrower shared rows; this projection does
not provide general OTLP field preservation or negotiation. See the
[registry wire contract](../registry/README.md) for version details.

### Selected read-time semantic mapping

`fabric --json spindle-otel-mapping --socket PATH --origin ORIGIN --record-id N`
reads exactly one retained record from the existing local Spindle socket. It
requires the exact origin and nonzero record ID; missing, aged-out, mismatched,
malformed, and unsupported records are refused. The versioned report covers V3
text logs, V3 gauge metrics, and V4 service-request spans only. It preserves the
Spindle origin and record/producer identity, original nanosecond timestamp,
metric physical unit, and explicit trace and parent identifiers. Large unsigned
identifiers and nanosecond quantities are decimal strings in the report.

The comparison uses the following selected OTel data-model concepts; the report
is Fabric JSON and is not serialized in the OTLP data model:

| Fabric source | Selected comparison |
| --- | --- |
| V3 text log `timestamp_ns`, `level`, `message` | LogRecord time, severity text, and string body. |
| V3 gauge `timestamp_ns`, metric `name`, `unit`, `value` | Gauge number point time and double value, with metric name and unit. |
| V4 service request `span`, operation | Span trace ID, span ID, optional parent span ID, and name. |

The service, outcome, one source timestamp, and duration remain explicit Fabric
fields; they do not establish OTel span start/end timestamps or a complete OTel
status mapping. The report carries source identity alongside the selected
fields and marks a successful origin-bound read with `custody_read: true`; the
pure mapper's caller-supplied identity is marked `false`.

The report compares the source with the existing Fabric projection using an
ordered `projection_losses` array of field paths and classes. The source
registry name is not carried directly in projected rows; timestamps change
units to integer milliseconds and any nonzero sub-millisecond remainder is lost.
Span durations convert from integer nanoseconds to floating-point milliseconds.
The metric row's `unit` is the local resource label; its physical unit remains
in `labels_json.metric_unit`. Provenance is stored separately in the existing
internal Parquet provenance column. The report is recomputed from retained raw
custody data, not stored as a new Parquet field, and is unavailable if that data
is no longer retained. This local report is a selected semantic comparison, not
an OTLP message, exporter, protocol implementation, or a claim of complete OTel
coverage.

The comparison is scoped to the OpenTelemetry [specification v1.63.0](https://github.com/open-telemetry/opentelemetry-specification/releases/tag/v1.63.0)
and [semantic conventions v1.37.0](https://github.com/open-telemetry/semantic-conventions/releases/tag/v1.37.0).
It does not synthesize absent observed/start/end times, instrumentation scope or
resource objects, histogram/summary/exemplar data, log bodies beyond the selected
text form, span events or links. Fabric-specific identity, custody, and other
domain extensions remain Fabric fields outside the selected semantic mapping.

### Versioned trace parents

The opt-in `fabrico11y/4` trace envelope uses the v3 context and producer lease
and retains its own descriptor. A bounded decoder checks the explicit trace
and span IDs before owning the tokens. The bridge preserves the optional
same-trace parent, the producer metadata and the wire version in the shared
trace schema. Parent IDs describe producer-supplied references. Trace storage
can retain late parents, unmatched references and duplicate claimed span IDs.

```mermaid
flowchart LR
    WIRE["Opt-in v4 trace frame"] --> DECODE["Bounded decoder and retained registry"]
    DECODE --> CUSTODY["Exact-byte Spindle custody"]
    CUSTODY --> BRIDGE["Bridge projects trace, span and parent IDs"]
    BRIDGE --> ROW["Trace Parquet and query"]
```

### Bounded structured metric series

The opt-in `fabrico11y/5` descriptor carries a bounded metric label map under
the leased run envelope. Spindle validates the original frame and reserves a
generation-bound series membership in the same savepoint as its raw record.
The canonical receiver scopes its own reservation by authenticated origin and
commits it with the original bytes, including when engine publication is
pending. Exact retries reuse the existing record. Engine recovery publishes
the pending record without a second accounting update.

The collector projects nested labels from custody into the shared metric
schema. For canonical V5 metadata the Gorilla ring groups repeated samples
without the varying sequence in the block key and restores every sample's
sequence on read. Parquet rows keep the full projected labels and the
separate Spindle provenance. [Collection limits](collection.md#structured-metric-labels)

```mermaid
flowchart LR
    WIRE["Opt-in V5 metric frame"] --> LOCAL["Leased Spindle custody + local series reservation"]
    LOCAL --> PROJECT["Custody projection with nested labels and provenance"]
    LOCAL --> CENTRAL["Authenticated canonical custody + origin series window"]
    CENTRAL --> ENGINE["Pending engine publish and recovery"]
    PROJECT --> RING["Gorilla ring with exact per-sample sequences"]
    PROJECT --> ROW["Metric Parquet and query"]
```

## Versioned service configuration

The shared loader reads bounded regular files. Explicit service launch paths
support versioned TOML and the existing JSON format. Collector profiles resolve
configuration per field, and the read-only inspector reports the selected
values and where they came from. [Settings](settings.md)

```mermaid
flowchart LR
    CFG["Versioned TOML and legacy JSON"] --> READ["Bounded configuration loader"]
    READ --> SPINDLE["Spindle custody configuration"]
    READ --> SERVER["Fabric Server receiver configuration"]
    READ --> PROFILE["Collector profile"]
    CLI["Flags and environment"] --> RESOLVE["Field precedence and defaults"]
    PROFILE --> RESOLVE
    RESOLVE --> DAEMON["fabric daemon"]
    RESOLVE --> SETTINGS["fabric settings"]
```

### Lineage and process attribution

Lineage in both directions is the union of separate upstream and downstream
traversals from the matched roots, each bounded by the requested depth. Agent
attribution checks known browser identities first, then the executable or process
name, a direct script invoked by a supported interpreter, and finally the unit
name. Arbitrary arguments do not establish agent identity. Unrecognized
processes in `agent.slice` retain the process-name fallback.

## 3. Integration and release

```mermaid
sequenceDiagram
    participant Author
    participant CI
    participant Develop as develop
    participant Owner as Release owner
    participant Main as main
    participant Gate as main-release
    Author->>CI: Open issue PR or dependent stack layer
    CI-->>Develop: Verify the current base and head
    Author->>Develop: Integrate reviewed layers bottom-up via trusted controller
    Develop->>Owner: Main PR with frozen head, base, tree and digest
    Owner->>Gate: Approve the candidate
    Owner->>Main: Merge the approved promotion
    Main->>CI: Qualify the actual main SHA and artifact bytes
    Owner->>Gate: Tag the qualified SHA and approve publication
```

The trusted develop integration controller validates authenticated live PR,
merge-preview, hosted checkout and independent review facts using the read-only
`cargo xtask integration verify` predicate from trusted develop. It serializes
landing and refreshes evidence on changes; the predicate does not authenticate
facts or mutate GitHub. The [contributor procedure](../CONTRIBUTING.md#current-base-integration-evidence)
defines the trust boundary and protected-path baseline. GitHub enforces the two
named development checks; independent review is enforced by this procedure.

The [promotion runbook](release-promotion.md) covers ref checks, the existing
branch divergence, and the release evidence required before tagging.

The development workflow runs the common workspace validation and release
restart smoke in `verify`. The parallel `native-acceptance` job exercises
exact coverage selectors, native proof and falsification checks, engine
recovery, and fuzzing. Scheduled and manual runs add the workflow-specific
tests without repeating the common group. Local candidate verification runs
the full acceptance tier.

Product CI builds use the Rust version in `rust-toolchain.toml`. Native verifiers
use independent compiler pins. The bootstrap reuses the managed OPAM switch when
the installed packages match the full lock. It reuses the Aeneas executable when
the lock and executable digests match its recorded build.

```mermaid
flowchart LR
    PRODUCT["rust-toolchain.toml"] --> WORKSPACE["Product Cargo builds"]
    VERUS["Verus Rust pin"] --> VERIFIER["Verus checks"]
    CHARON["Charon nightly pin"] --> EXTRACT["Rust extraction"]
    OPAM["Frozen OPAM lock"] --> SWITCH["Validate switch packages"]
    SWITCH --> AENEAS["Aeneas build and binary digest"]
    EXTRACT --> LEAN["Lean proof checks"]
    AENEAS --> LEAN
```

### CI tool images

The tool-image workflow builds two Linux x86-64 Fedora images when trusted
`develop` changes affect provisioning. The common image contains Rust,
Jujutsu, and Weaver. The native image shares the common layers and also
contains the proof and fuzz toolchains and the native engine test binary.
Installed tools live under `/opt/fabrico11y`, outside the Actions home mount.
A trusted manual dispatch can also build a separate seeded common candidate.
Its registry compiler entries are available only to compatible release builds.
Every job builds the current workspace in its own Cargo target directory.

```mermaid
flowchart LR
    Pins["Trusted develop revision and tool pins"] --> Common["Build common image"]
    Common --> Native["Build native image"]
    Common --> Seed["Build optional common compiler seed"]
    Common --> Offline["Verify installed tools without network"]
    Native --> Offline
    Seed --> Offline
    Offline --> Registry["Publish images and record digests"]
    Harness["Qualification workflow changes"] --> Sim["Run deterministic plan and report fixtures"]
    Registry --> Plan["Validate source and public digest on explicit live dispatch"]
    Plan --> Cold["Compare both lanes on each hosted VM"]
    Cold --> Warm["Repeat with exact cache hits on fresh hosted runners"]
    Warm --> Review["Review adoption in development checks"]
    Review --> Verify["Qualify the common image for verify"]
    Review --> Acceptance["Qualify the native image for native-acceptance"]
```

Routine qualification checks simulate plan and report behavior with offline
fixtures. An explicit live comparison runs both variants on the same hosted
VM for each cold or warm pair. Each lane uses a fresh container store. Warm lanes restore
only their exact trial cache. For the Rust 1.100.1 transition, both required
development jobs start from pinned Fedora and install the checkout's compiler.
The native job installs its separate proof, fuzz and engine tools. Updating a
tool-image digest requires a matched qualification run on the new compiler.
Dependency source archives can be reused across revisions.
Compiled Cargo and fuzz archives require the exact tested commit and
compatible build inputs.
Only successful `develop` pushes publish these caches. See
[CI image qualification](ci-images.md) for the comparison and adoption procedure.

## 4. Single-Host and Distributed Deployment

`cargo xtask collection install-stack` provisions a co-located rootless user service stack confined inside `fabrico11y.slice` (`MemoryHigh=256M`, `MemoryMax=512M`, `CPUQuota=15%`, `IOWeight=30`, `TasksMax=64`) with explicit `TMPDIR=/data/tmp` and `KillMode=control-group`. Its units omit rootless namespace mounts (`PrivateTmp` and `ProtectSystem=strict`) that fail under SELinux user managers.

The local Spindle and collector path can run without a receiver. A fleet runs the same local path on each host and forwards multiple persistent origins to one canonical authority. Both ends of a remote handoff use loopback listeners and the tunnel supplies the authenticated cross-host transport. The receiver's original-byte ledger and rebuildable analytical projection report separate per-origin progress. See [local collection](collection.md#choose-a-deployment) and [multi-host setup](canonical-custody.md#connect-multiple-hosts).

The optional NixOS ingress socket starts after network readiness. Its socket-activated proxy owns the remote listener while Fabric Server keeps its loopback listener. [NixOS setup](nix-installation.md#loopback-preserving-remote-proxy-private-ipv6--wireguard-mesh)

The opt-in [batch adapter](collection.md#sequential-terminal-reports) persists
one terminal report before submission. It reuses a Spindle generation across
different run identities. If a receipt is lost, the same wire identity and
bytes are submitted again while the generation remains valid. Confirmed
receipts are retained within the outbox limit.

```mermaid
flowchart LR
    Client["Terminal run report"] --> Pending["Commit report to private outbox"]
    Pending --> Spindle["Submit exact bytes to Spindle"]
    Spindle --> Receipt["Persist matching custody receipt"]
    Spindle -->|Capacity refusal before submission| Refused["Report not staged"]
    Spindle -->|Outcome unknown| Replay["Reopen and replay within lease"]
    Replay --> Spindle
    Replay -->|Lease expired| Recovery["Retain unresolved report"]
```

```mermaid
flowchart LR
    subgraph HostA["Host A · fabrico11y.slice"]
        SpindleA["Spindle local custody · origin A"] -->|"Private Unix socket"| CollectorA["Local collector and Parquet"]
        CollectorA --> LocalA["fabric query"]
    end
    subgraph HostB["Host B · fabrico11y.slice"]
        SpindleB["Spindle local custody · origin B"] -->|"Private Unix socket"| CollectorB["Local collector and Parquet"]
        CollectorB --> LocalB["fabric query"]
    end
    subgraph Receiver["One Fabric Server authority"]
        Server["Loopback receiver"] -->|"foreground custody and readback"| Admission["Fair admission · FIFO · 500 ms"]
        Admission --> Ledger["Canonical ledger · per-origin custody"]
        Admission -->|"projector try-admission after quiet interval"| Replay["Bounded replay · 8,192 rows / 8 MiB"]
        Ledger --> Replay
        Replay -->|"release storage guards before apply"| Projection["Canonical projection · per-origin visibility"]
    end
    SpindleA -->|"Optional tunnel · credential A"| Server
    SpindleB -->|"Optional tunnel · credential B"| Server
    Projection -->|"Reader credential · source-fenced query"| Query["fabric-query or fabric-mcp"]
```

In baseline SQLite mode, foreground custody and canonical readback share the
fair admission queue and one connection. The background projector attempts a
bounded replay only after its canonical activity generation stays unchanged
and no foreground operation is active for one 25 ms quiet interval. It checks
again after nonblocking admission and connection acquisition, then releases both
storage guards before applying rows to Parquet. Sustained foreground canonical
work can leave the analytical projection behind while canonical custody remains
authoritative and original-byte readback continues under its existing admission
deadline. Replay catches up when a quiet interval becomes available; this is not
a maximum projection-lag guarantee. A foreground call that starts after the
projector's final idle observation may wait behind the one bounded replay already
started.

## Service self-telemetry custody

Service exporters submit observations through the local SDK into a dedicated
Spindle socket and custody directory. Each service instance owns a bounded SDK
queue. The telemetry Spindle owns a separate persistent origin and can forward
through the existing canonical protocol. Use separate local projection storage
when inspecting this origin alongside the workload Spindle origin.

```mermaid
flowchart LR
    SPN["Workload Spindle"] -->|"bounded SDK queue"| TELE["Telemetry Spindle socket and custody"]
    SRV["Fabric Server"] -->|"bounded SDK queue"| TELE
    TELE -->|"distinct origin and credential"| SRV
    TELE -->|"origin-bound reads"| LOCAL["Local telemetry projection"]
```

The telemetry Spindle runs with self-telemetry export disabled. Services suppress
per-record telemetry for activity on this lane and report queue and delivery
diagnostics locally.

## Bounded run and attempt evidence manifests

`fabric-evidence::evidence_manifest` (also available through the existing
`fabric-core::evidence_manifest` path) defines a versioned Sans-I/O JSON contract for
immutable run context, attempt-specific overrides, and observation references.
An envelope contains one shared run manifest, bounded attempt manifests that
reference it by ID and digest, and observations that reference an attempt by ID
and digest. Observations carry record digests and time provenance rather than
copying run context. Digest roles are distinct Rust types for run manifests,
attempt manifests, shared artifact content, each observation's original
artifact bytes, exact canonical record bytes, and physical files.

Run and attempt digests use `fabric.manifest.canonical-json.v1`: SHA-256 over
compact UTF-8 JSON for the closed typed payload, excluding its own `digest`
member. Run payload keys are ordered `schema_version`, `immutable_id`, `code`,
`source_tree`, `configuration`, `inputs`, `dataset`, `cohort`, `evaluator`,
`toolchain`, `capture_policy`, `artifacts`. Attempt payload keys are ordered
`schema_version`, `immutable_id`, `run`, `overrides`. Nested artifact keys are
`kind`, `locator`, `media_type`, `digest`; digest keys are `algorithm`,
`representation`, `hex`; references use `id`, `digest`; overrides use `kind`,
`artifact`. Available disclosure values are `{"state":"available","value":...}`;
other states contain only `state`.

The profile uses integer-only numeric values. It emits non-ASCII scalar values
as UTF-8, escapes quotes and backslashes, uses JSON escapes for control
characters (`\b`, `\t`, `\n`, `\f`, `\r`, then lowercase `\u00xx` for other
U+0000..U+001F controls), does not escape `/`, and emits no spaces or trailing
newline. It has no generic maps,
duplicate-key parsing, floating-point values, or arbitrary input JSON
normalization. The decoder rejects duplicate struct members. `canonical_bytes`
and validation recompute manifest hashes before accepting the declaration.
Changing field order, escaping, enum spelling, or payload fields requires a new
profile version and known-answer vector.

Artifact content, original artifact, canonical record, and physical-file claims
use SHA-256 over their respective exact bytes (`exact_bytes`), including source
or storage trailing newlines. Typed `verify_exact_bytes` methods compare these
claims against supplied bytes. An application file and its submitted record can
therefore have different digests while retaining explicit roles.

The manifest canonical profile is not the canonical result encoding for #196.
Application-defined results need a separate closed, versioned result schema and
its own canonical byte profile. Until that exists, canonical-record digests
identify the exact accepted payload bytes, and original artifact files retain
their own exact-byte digests.

The decoder rejects wire bodies above 64 KiB before JSON parsing. The JSON
encoder uses a 64 KiB capped writer so escaping cannot grow an unbounded
intermediate; this matches the existing 64 KiB observation frame budget.
Envelopes contain at most 64 attempts and 64 observations; a run has at most 32
artifacts. An attempt allows up to 32 unique input overrides and one each of
the evaluator, toolchain, and capture-policy overrides. If any input override
is present, those entries replace the entire run input set in their declared
order; they are not appended or matched to run entries by locator. With no
input override, the attempt inherits the run's complete explicit input
disclosure. An empty
attempt-level replacement cannot be encoded, so attempt-level clearing is not
supported; an empty `available` input list remains an explicit run-level empty
set. IDs are at most 128 bytes; artifact locators 1,024 bytes; media types 128
bytes; clock IDs 128 bytes; clock sources 256 bytes. Fields use explicit
`available`, `unavailable`, `redacted`, `unknown`, and `inapplicable` states.
Each supplied source,
observed, custody, or verified time carries a clock ID and source; timestamps
from different clocks have no global order guarantee. This contract does not
activate collection, storage, telemetry migration, or custody verification.
