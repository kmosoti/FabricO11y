# SDK and Spindle local collection

Spindle is a Linux user service for local durable observation custody. Rust
applications use `fabric::sdk`; other harnesses keep one `fabric-adapter` process
open and send JSONL commands. New collection writes typed v2 observations; legacy
prototype APIs and `observation::read_legacy` preserve v1 without inventing units.
See the [SDK](contracts/sdk.md) and [collector](contracts/spindle.md) contracts.

## Choose a deployment

| Deployment | Custody and query path |
| --- | --- |
| Single host, local only | Spindle retains observations locally with `forwarding` omitted. The local collector projects Spindle observations from its Unix socket for `fabric query`. |
| Single host, co-located receiver | `install-stack` provisions Spindle, the local collector, and Fabric Server. The local and canonical projections have separate progress. |
| Multiple hosts, one receiver | Spindle forwards each origin through a loopback tunnel to one Fabric Server. Each host can run its own collector. Use `fabric-query` for source-fenced receiver queries. |

## Check live readiness

`fabric production-ready --json` checks the resident collector's Doctor report
and the local Spindle status. The default check stays on this host. Use
`fabric production-ready --require-canonical --json` when this host
must also reach its authenticated receiver and find its exact Spindle origin in
the receiver's current progress. The receiver authority must match the running
Spindle's configured forwarding authority. The supplied credential must
authorize reading this origin. Use `--server-endpoint` and
`--reader-credential-file` to override service settings. The Spindle socket
follows the explicit option or environment, the collector profile, the Spindle
settings, and then the default socket.

JSON, `--table`, and `--arrow` report each probe and its reason. Exit status is
0 for ready, 2 for an observed unhealthy collector, missing canonical origin,
unconfigured forwarding authority, or authority mismatch,
and 3 when required evidence is unavailable. These results describe current
service responses. Use `fabric projection-ready` for a particular receipt and
`fabric guide` for the documented proof scope.

For local-only host collection, start Spindle with the
[local installer](#install-and-configure). Install [the repository slice unit](../config/fabrico11y.slice)
in the user unit directory and reload the user manager. Create the data and
scratch directories on local disk with write access for the service user, then
start the collector in the slice.

```sh
systemd-run --user --collect --unit=fabric-daemon-local --slice=fabrico11y.slice \
  --setenv=TMPDIR=/data/tmp \
  /data/cargo-target/release/fabric --data-dir /data/fabrico11y --tmp-dir /data/tmp daemon \
  --spindle-socket "$XDG_RUNTIME_DIR/spindle/spindle.sock"
/data/cargo-target/release/fabric --data-dir /data/fabrico11y query metrics --since 1h --json
```

Use a separate data directory and runtime socket directory for a second collector
on the same host. After disconnecting a receiver tunnel, local recording and
projection continue while the needed payloads remain in local custody and there
is space to accept new records. Previously reclaimed records require receiver
access for replay. See [multi-host receiver setup](canonical-custody.md#connect-multiple-hosts).

## Install and configure

Build the production executables and runnable harness, then install for the current
Linux user. Installation resolves `HOME`, `XDG_RUNTIME_DIR`, `XDG_CONFIG_HOME`
and `XDG_STATE_HOME` (the latter two default under the home directory), creates
private collection directories and writes an SDK-only configuration. Existing
files must match exactly; conflicts report the path and require explicit backup
or relocation. Custody is never replaced. Repeating an identical installation is
safe. Installation does not activate the service.

```sh
CARGO_BUILD_JOBS=2 cargo build --release --workspace --bins --examples
cargo xtask collection smoke
cargo xtask collection install
systemctl --user daemon-reload
systemctl --user enable --now spindle.service
~/.local/bin/spindle status "$XDG_RUNTIME_DIR/spindle/spindle.sock"
cargo xtask collection smoke --socket "$XDG_RUNTIME_DIR/spindle/spindle.sock"
```

The isolated smoke starts the actual Spindle executable, runs Rust and Python
harnesses through the SDK and persistent adapter, checks exact exported records,
restarts the daemon against the same custody and verifies recovery and continued
submission. Its processes and storage are temporary. `--socket` checks an existing
idle SDK-only service by adding four records; it never stops that service or deletes
its records. For installed-service restart acceptance, export before restarting,
run `systemctl --user restart spindle.service`, compare the export after restart,
then run the socket smoke again. A successful smoke is JSON with `passed: true`.
Use `--bin-dir /absolute/path` to select another built binary directory; it must
also contain `examples/agent_harness`. Both modes have bounded child deadlines.

## Coupled stack installation (`Spindle` + `fabric-server` + `fabric-daemon`)

For the full production telemetry and canonical custody pipeline, install all three user services inside `fabrico11y.slice` using `install-stack`:

```sh
cargo build --locked --release --workspace --bins --examples --target-dir /data/cargo-target -j 4
/data/cargo-target/release/xtask collection smoke --bin-dir /data/cargo-target/release
/data/cargo-target/release/xtask collection install-stack \
  --bin-dir /data/cargo-target/release \
  --data-dir /data/fabrico11y \
  --tmp-dir /data/tmp \
  --listen 127.0.0.1:17440
systemctl --user daemon-reload
systemctl --user enable --now fabric-server.service spindle.service fabric-daemon.service
/data/cargo-target/release/xtask collection smoke \
  --bin-dir /data/cargo-target/release \
  --socket "$XDG_RUNTIME_DIR/spindle/spindle.sock"
fabric custody --json
fabric doctor --json
```

`install-stack` validates non-`/tmp` paths (including XDG layout paths) and a loopback non-zero `--listen` address, installs the six release executables (`fabric`, `spindle`, `fabric-server`, `fabric-adapter`, `fabric-query`, `fabric-mcp`), provisions distinct `0600` credentials (`spindle-node.token`, `fabric-reader.token`), binds Spindle's persistent `origin` and `fabric-server`'s canonical `authority` inside `server.json` and `spindle.json` (`reclaim_confirmed: false`), and writes rootless-safe systemd user units (`fabrico11y.slice`, `fabric-server.service`, `spindle.service`, `fabric-daemon.service`). `fabric-server.service` and `spindle.service` use `Type=notify` (`READY=1` after socket bind); `fabric-server` and `fabric-daemon` handle `SIGINT`/`SIGTERM` gracefully while `spindle.service` stops gracefully via `ExecStop=spindle stop`, so ordered startup and shutdown work cleanly across all three units. Repeating an identical `install-stack` run is idempotent (both offline and while services hold active custody locks); any conflicting pre-existing file fails preflight before mutating custody state and must be explicitly backed up before retry. Note that `fabrico11y.slice` has no `[Install]` section—enable only the `.service` units, which activate `fabrico11y.slice` automatically via `Slice=fabrico11y.slice`.

Configuration uses absolute paths without environment or tilde expansion. Optional
collectors require explicit configuration. For direct `spindle serve CONFIG`,
create private parent directories first. Storage creates exactly one directory
below an existing parent and synchronizes both directories before submissions.

`status` remains readable at quota exhaustion. `read SOCKET [AFTER]` returns at
most one record and its increasing local ID; repeat with that ID for pagination.
`export` captures the durable high watermark, then paginates that finite prefix
to JSONL while collection may continue. `stop SOCKET` is a graceful local shutdown. Service
access uses the same UID, a private socket parent and a mode 0600 socket.

An optional file entry is `{"id":"application","path":"/absolute/app.log",
"format":"text","replay":false}`; `jsonl` accepts bounded JSON objects and
preserves their fields in `json_log`. Only regular files are accepted; symbolic
links and FIFOs are refused. New sources start at the current end. Set `replay`
explicitly to collect existing contents. Source IDs must be unique and stable.
Offsets refer to source bytes; incomplete lines wait. Oversized, malformed or
invalid records produce explicit gap records. Renamed files drain their open
descriptor before the replacement starts; truncation or changes behind the last
offset produce a gap. Restart with a different inode records the missing coverage
before reading the replacement. File identity uses device/inode and a persisted
32-byte tail fingerprint; undetectable inode reuse with an identical fingerprint
is a remaining filesystem limitation.

An optional journal entry is `{"unit":"application.service","system":false,
"replay":false,"include_self":false}`. Only journals accessible to the user are
read. A saved cursor is checked against the first returned entry; absence records
a gap before advancing. Empty initial attachment persists a time boundary.
Permission failures and missing journal capabilities appear in source status.
Spindle's identifier and unit are excluded unless explicitly enabled. A bounded
`journalctl` subprocess has a 250 ms deadline, a 256 KiB output limit and is reaped.
Persistent oversized native journal entries may pause the source with an explicit
status rather than skip an unknown cursor.

Optional `host` sampling reads bounded `/proc` snapshots and configured filesystem
capacity. CPU units are kernel ticks, disk sectors are converted using Linux's
512-byte accounting unit, and memory/network/capacity use bytes. Counters are raw,
not rates; first samples, boot changes and decreases set `reset`. The producer
generation includes the boot ID. Missed or partially collected intervals are
reported as gaps on recovery and never backfilled. Polling bounds source work;
health is maintained in memory and does not recursively collect itself.

`fabric snapshot --summary --json` returns the live snapshot's host name,
capture timestamp, and counts of observed processes, cgroups, filesystem churn
entries, and units. The counts are taken from the same `HostSnapshot` used by
the full command; the summary does not include detail rows or recollect data.
The command requires JSON output. Without `--summary`, `fabric snapshot` keeps
its full JSON, Arrow, and table outputs.

### Inspect cgroup device memory

`fabric device-memory --cgroup /user.slice/job.scope --json` inspects the selected
normalized cgroup v2 membership path. The command also defaults to JSON when
stdout is not a terminal. It does not select the current process's cgroup
implicitly; pass the path to inspect. `--table` and `--arrow` are unsupported.

The `fabric.cli.v1` payload reports `availability` as `available` or
`interface_unavailable`. An available snapshot reports `scope` as `root` or
`non_root`, followed by lexically sorted region identifiers. A missing file or
region value is `null`; a measured zero remains `0`. A configured `dmem.max`
value is encoded as `{"kind":"bytes","bytes":N}`, while its kernel `max`
sentinel is `{"kind":"unbounded"}`. For example:

```json
{
  "schema_version": "fabric.cli.v1",
  "generated_at_unix_ms": 1795014000000,
  "command": "device-memory",
  "data": {
    "availability": "available",
    "cgroup_path": "/user.slice/job.scope",
    "scope": "non_root",
    "regions": [
      {
        "identifier": "gpu0",
        "capacity_bytes": null,
        "current_bytes": 0,
        "peak_bytes": null,
        "max_bytes": { "kind": "unbounded" }
      }
    ]
  }
}
```

GPU fields already present in each host snapshot are also projected into local
metrics. The `gpu.memory.used` and `gpu.memory.total` metrics use `By`,
`gpu.busy` uses `%`, and `gpu.temperature` uses `Cel`. Each point carries the
sysfs `card` and `vendor` labels. An absent vendor file is represented by
`unknown`. Unavailable fields and busy percentages outside the inclusive
0–100 range are omitted. Measured zero is retained.

### Export selected host signals to Fabric Server

The resident collector can send summaries from its existing Linux snapshots
through local Spindle custody. Set a stable, unique node name on each host. The
name is used in the canonical resource filter alongside the authenticated
Spindle origin.

```ini
# systemctl --user edit fabric-daemon.service
[Service]
Environment=FABRIC_HOST_EXPORT_NODE=node-a
```

After restarting the collector, the exporter creates at most 20 observations
per 30 seconds. The export includes CPU, memory and I/O pressure,
available memory and used swap, CPU and memory for configured cgroup slices,
systemd state counts, and path-free filesystem churn totals. Individual
processes, file paths, and unit names stay local. Cgroup CPU totals are
counters with reset markers on their first observed value and when they
decrease.

Configure Spindle forwarding separately. The authenticated origin identifies the
source when a display hostname is duplicated. Reserve the `fabric.host-export`
producer name for this exporter. With the [investigation environment](investigation.md)
configured, use the origin from `spindle status` to query the raw samples.

```sh
fabric-query query <<'JSON'
{"version":1,"query_id":"host-node-a","scope":["SPINDLE_ORIGIN"],"filter":{"resource":"host/node-a"},"operation":{"operation":"evidence"}}
JSON
```

The exporter leaves host collection running through outages. Its SDK queue
holds at most 40 observations and retries the same bytes on an uncertain local
submission. New samples can be dropped before Spindle custody when the queue
saturates. The local metrics
`fabric.host_export.dropped_total` and
`fabric.host_export.submit_retries_total` expose that pressure. Only samples
accepted into Spindle have a durability guarantee. The collector keeps its
original local observations and skips export copies for its configured node
when reading local Spindle custody. Let that local cursor catch up before
changing or removing the exporter node name if you want to avoid projecting
copies already queued under the old name.

## Admission and custody

`try_record` reserves one preallocated payload slot and performs bounded validation
and encoding. It returns explicit acceptance/refusal and never waits on disk or
transport. Caller-owned data and process/allocator overhead are outside the SDK
payload reservation. The one delivery worker retains the charged slot until a
matching durable receipt arrives. `flush(Instant)` snapshots the accepted sequence
frontier and waits for custody through that frontier. A timeout has an unknown
outcome: retry the same identity and bytes. Drop closes admission immediately;
pending memory data requires a successful flush before dropping the client.

Wire submissions are a big-endian u32 length followed by the original JSON.
Input is limited to 64 KiB and 16 nesting levels before owned deserialization.
Control frames use `command` (`status`, `read`, `stop`, `lease`, `fabric_progress`).
Responses are bounded to input size plus 8 KiB; only one read record is returned
per request. Every connection has an absolute deadline. V2 generations use the
kernel UUID source. V3, V4 and V5 use authenticated leases issued by Spindle.

SQLite commits the record, retry identity and source checkpoint in one
transaction. DELETE journaling, synchronous EXTRA, a bounded page count and an
explicit reserve account for rollback recovery. At least half the configured
quota is reserved for rollback and metadata overhead. Existing larger databases
are refused. Payload reclamation requires an explicitly configured canonical
authority and a matching durable contiguous receipt. Canonical history is retained.
Receipts imply a successful local filesystem synchronization, subject to the
filesystem and storage device honoring that operation; they do not imply remote
replication. Clear or migrate custody only with the service stopped. Preserve the
whole custody directory when making an offline backup.

Producer names `host`, `file:*` and `journal:*` are reserved for collector sources.
Identity is `(producer,generation,sequence)`. A duplicate succeeds only for the
exact same submitted bytes; changed serialization or payload is a conflict. A
new SDK process creates a new generation; applications requiring retry across
process death must persist the complete original envelope themselves. Registry
descriptors are retained and compared exactly under their registry ID.

### Structured metric labels

The opt-in metric envelope uses `version: 5` and `registry: "fabrico11y/5"`.
It keeps the leased identity and run context used by v3. A metric may omit
`data.labels` or provide an object of up to eight string pairs. Keys are 1–64
ASCII bytes, start with a letter or underscore, and continue with letters,
digits, underscores, dots or hyphens. Values are at most 128 UTF-8 bytes.
Control characters, duplicate keys and reserved collector metadata keys are
refused. The collector nests the dimensions under `labels` in `labels_json`
and retains the producer, generation, sequence and run metadata. Send V5
through Spindle custody. The separate `ingest.sock` path refuses V5 observations
and direct envelopes that claim to be V5 Spindle projections.

Spindle allows 64 active series per producer and 1,024 across the local store,
with at most 2,048 series-to-generation memberships. The canonical receiver
allows 64 per authenticated origin and 1,024 across the receiver. Producer,
resource, metric name, unit, type and label pairs form the logical key. A
series refused at capacity does not move the record frontier. An exact retry of
an accepted observation retains its original receipt and reservation behavior.

Local memberships retire when an expired generation can be pruned after
confirmed handoff. The receiver retires its accounting entries after one hour
of inactivity. It measures that window with its own admitted clock and
persists the latest accepted time floor, so a backward clock adjustment cannot
rewind the window. Retirement releases accounting space and retains accepted
record bytes under the existing custody policy.

## Check receipt projection

Save the receipt JSON returned by Spindle and record the Spindle origin associated
with the submission. The receipt file can contain the receipt itself or the full
`result: receipt` reply. Use `--receipt -` for standard input.

```sh
fabric projection-ready --origin "$SPINDLE_ORIGIN" --receipt receipt.json --wait 30s --json
```

Exit 0 means the exact observation was read from committed local Parquet. Exit 3
means custody was verified and the projection frontier was still behind. Exit 4
means evidence was unavailable, including a wrong origin, mismatched identity,
legacy projection, unreadable storage, or raw data removed by retention. Exit 2
indicates invalid arguments or receipt JSON. The result contains the observed
frontier when readable. Allow up to five minutes with `--wait`, or omit it for a
single bounded check. The check does not start collection or flush data.

Upgrade local Spindle, the collector, and readers together. Existing files remain
queryable. Earlier projected observations have no receipt provenance, and older
readers cannot read files with the new internal provenance field. Keep an existing
collector data directory bound to its existing Spindle store across the upgrade.

## Harnesses and adapter

Run `cargo run -p fabric --example agent_harness -- SOCKET [GLOBAL_RUN_UUID]`, or
`python3 fabric/examples/agent_harness.py SOCKET PATH_TO_ADAPTER [GLOBAL_RUN_UUID]`.
Both examples use v3; passing the same global UUID joins their observations. The
Python example also waits for Fabric custody and requires configured forwarding.
The older `examples/agent_harness.py` continues to demonstrate the v2 adapter.
The [generated tool examples](../examples/generated-tool/README.md) use the same
client or adapter instance as their harness.

The adapter accepts `record` with typed `data` and `timestamp_ns`, `flush` with
`timeout_ms` (capped at 30 seconds), and `status`. Every command returns one JSON
line. Inputs are bounded before decoding; oversized lines are rejected and close the adapter after its bounded final flush.
EOF triggers one additional flush with a two-second deadline and a structured
`eof_receipt` or error reply. Diagnostics use stderr. A successful memory admission
alone is never a durable receipt.

Executable delivery arithmetic is checked by Verus and linked to the SDK;
[collection verification](collection-verification.md) distinguishes those guarantees
from the unverified SQLite, transport, SDK worker and source adapter boundaries.


For shared runs, construct `RunContext::new()` once or deserialize the context
passed by the parent process, then use `RunClient::new(config, context)` in each
Rust process. Pass the same JSON context to child adapters:

```sh
fabric-adapter SOCKET PRODUCER --run-context '{"run_id":"f404b128-2c19-412f-bcd0-823f9c1f1b31"}'
```

Agent-run and tool-execution payloads use that same UUID in `data.run_id`.
`flush` in context mode confirms local custody; `flush_to_fabric` waits for
canonical custody. `context` returns the shared identity; `renew` replaces the
lease only after all accepted records have local custody. Leases normally last
24 hours. Pending stored records remain forwardable after expiry, while new
records and retries are refused. The service permits at most 128 retained
generations and fails lease decisions closed if wall time falls behind its
persisted clock floor.

### Sequential terminal reports

Use one batch adapter and one private disk-backed outbox when a producer
reports many separate runs. Use a private directory under trusted ancestors
and launch the adapter with an absolute path. Root-owned sticky directories
such as a disk-backed `/var/tmp` can hold a private parent.

```sh
fabric-adapter SOCKET PRODUCER --batch-outbox /absolute/private/batch-outbox
```

Send one JSON line per report. Generate the report UUID once and keep the
context, data, and timestamp unchanged if retrying that report.

```json
{"command":"record","report_id":"edd65cef-e5aa-4f95-8ae6-6b30f9edb662","context":{"run_id":"f404b128-2c19-412f-bcd0-823f9c1f1b31"},"data":{"kind":"agent_run","agent":"batch","run_id":"f404b128-2c19-412f-bcd0-823f9c1f1b31","duration_ns":1000,"status":"ok"},"timestamp_ns":1795014000000000000}
```

A returned receipt confirms local Spindle custody. The batch adapter
serializes delivery through one authenticated generation and retains one
unresolved report at a time. Reopen the same outbox with the same producer and
Spindle origin after a restart. The adapter replays the saved bytes before
accepting a different report. It can return the original confirmed receipt
for the same report UUID. Use `status` to inspect pending delivery and
read the persisted Spindle `origin` that scopes the receipt. Use `flush`
to retry within a caller-supplied deadline.

A record response with `delivery_state: "custody_confirmed"` includes a
local receipt; `projection: "unchecked"` does not assert query visibility.
Use `fabric projection-ready` with that receipt to check projection. A
`generation_capacity` error with `delivery_state: "refused_before_acceptance"`
means the new report was not staged or submitted. Its aggregate `capacity`
contains the retained generation count and limit. Reuse an existing valid
batch outbox for sequential reports. An `outcome_unknown` response means a
staged report may already have reached custody; preserve its outbox and
retry the exact report rather than creating a new identity.

Authorized local `spindle status SOCKET` includes `generation_capacity` when the
count is available. It reveals no generation or producer identities. Expiry
alone does not guarantee a free slot: a generation with outstanding custody
also needs confirmed forwarding before its metadata can be retired.

### Application-defined terminal results

In batch mode, `record_application` accepts an application JSON object as an
`artifact_json` string, together with a report UUID, run context, versioned
schema, producer completion time and its clock/source, and a `scope` containing
the configured producer and pinned Spindle origin. On a fresh outbox, obtain
the origin from `spindle status "$XDG_RUNTIME_DIR/spindle/spindle.sock"` and
use its `status.origin` value; batch status has no origin before its first lease. `parent_report_id` may be
null or a same-scope UUID. The outer `timestamp_ns` is a separate caller-supplied
observation time; neither time is a custody timestamp.

```json
{"command":"record_application","report_id":"edd65cef-e5aa-4f95-8ae6-6b30f9edb662","context":{"run_id":"f404b128-2c19-412f-bcd0-823f9c1f1b31"},"scope":{"origin":"SPINDLE_ORIGIN","producer":"batch"},"parent_report_id":null,"schema":"example.result.v1","producer_completion":{"unix_ms":1795014000000,"clock":{"clock_id":"producer-wall","source":"worker","uncertainty_ms":null}},"artifact_json":"{\"label\":\"caf\\u00e9\"}\n","timestamp_ns":1795014000000000000}
```

For policy-protected application intake, start a new batch outbox with
`--protected-policy POLICY_FILE SPINDLE_ORIGIN` after `--batch-outbox PATH`.
The policy file must be a private owned regular file. It contains version 1,
`policy_id`, `max_input_bytes`, `max_work`, and `rules` with a field `name` and
`scalar_type` (`null`, `boolean`, `integer`, or `text`). Only explicitly listed
top-level scalar fields are captured; unknown fields, nested objects and arrays
are omitted under version 1. The operator controls the policy file and expected
origin.

Version 2 uses `rules: []` and a `paths` array. Each path is a nonempty array
of literal object keys, at most eight segments deep and 8,192 key bytes across
the policy. Its action is `scalar` with
a `scalar_type`, `redact`, or `scalar_array` with a homogeneous `scalar_type`
and `max_items` from 1 to 32. A redacted field becomes the fixed string
`[REDACTED]`; no value-derived marker is emitted. Arrays are captured in full
only when every item matches and the declared bound holds, so their length is
disclosed when captured. Unknown siblings remain omitted. Duplicate or
prefix-conflicting paths and wildcard keys are rejected. Version 2 policies
have a separate bounded transformation work budget of at most 8,388,608 units;
input remains limited to 4 KiB. Version 1 policies and their digests are
unchanged.

Protected `record_application` transforms the artifact before any digest or
outbox stage. The returned `capture` includes the policy identity, digest,
source class, captured-byte digest and fixed omission classes; it never includes
omitted names or values. In this mode the original-artifact digest names the
permitted captured bytes, rather than the unfiltered input. Canonical verified
readback returns the same `capture` metadata. Metadata outside `artifact_json`
is not filtered by this policy.

Protected outboxes cannot be opened in ordinary batch mode. If the policy or
expected origin changes, the outbox reports `policy_state: "held"`, keeps any
pending frame, and refuses replay and new capture. Restore the original policy
and origin to resume exact replay. Policy changes are read on restart; updating
the file does not revoke an already running process's policy. Existing ordinary
outboxes and v1 reports retain their behavior. Direct Spindle submission,
ordinary batch outboxes, and other collectors do not enforce this policy.

The adapter validates the bounded application profile and actual v3 frame
before staging. It persists the canonical application envelope and original
artifact digest, not a separate copy of `artifact_json`. Select the fields to
publish before submission: canonical payload contents and the source digest
are retained in custody. Keep the original bytes separately to verify that
claim later. The profile's limits and numeric restrictions are documented in
[architecture](architecture.md#application-result-envelope).

A successful response includes `receipt`, `original_artifact_digest`, and
`application_payload_digest`. `durably_staged: true` means the outbox staged
the frame before delivery; after confirmation it retains the receipt rather
than the frame. A lost reply may produce `outcome_unknown` with
`durably_staged: true`; reopen the same outbox and retry the identical request.
A changed original spelling under the same report UUID conflicts even when
it has the same canonical payload. The digest claims name application bytes,
not the enclosing v3 frame. Projection remains unchecked until separately
verified. An outbox at capacity returns `full` before accepting a new report.

Report-ID deduplication belongs to the one persistent outbox. Separate outboxes
can accept the same producer, origin and report ID under different generation
identities. Scope labels do not authenticate a user or authorize reading a
parent. The adapter records the supplied producer completion claim and a local
`outbox_staged_at` observation in the same SQLite transaction as the frame and
sequence. Its `system_time.unix_ms` clock is sampled by
`batch_outbox.stage_transaction` before commit; it is not a commit/fsync time,
a Spindle acknowledgement time, or a visibility time. Clock values from
different sources are not necessarily comparable.

Query a report in this owner outbox, whether pending or confirmed:

```json
{"command":"report_status","report_id":"edd65cef-e5aa-4f95-8ae6-6b30f9edb662"}
```

The response has `report_status` null when absent. Otherwise it contains the
local `delivery_state`, optional receipt, and `application_timing`. A pending
report is `outcome_unknown`; a confirmed report is `custody_confirmed`.
`application_timing` is null for non-application reports and for older outbox
rows whose timing was never recorded. Existing v1 outboxes migrate without
inventing timestamps. The completion time, local stage observation, receipt,
and first verified visibility are separate facts; Spindle acknowledgement and
visibility timestamps are not recorded here.

The batch adapter also accepts `compare_snapshots` with explicit `baseline`
and `candidate` application references and `timeout_ms` in 1..=30000. Each
reference contains a report UUID, `payload_digest` claim and optional
`expected_source_id`, using the same shape as a known case reference. Both
roots and all named known cases are verified through the configured owner
outbox and canonical Reader within one total deadline. No parent relationship
is assumed. The result retains the full roster and counts, reports missing or
unrecognized measurements as unavailable, and emits signed differences as
decimal strings.

A measurable case uses application schema `fabric.snapshot.case-measurement.v1`
with an object containing `schema`, `case_id`, the complete snapshot
`definition`, signed integer `value`, and boolean `exact`. The report's case ID
and full evaluator, configuration, unit and aggregation must match its frozen
boundary. A recognized malformed or mismatched measurement fails the comparison;
other schemas do not supply a value. Results are observational and make no
causal or statistical significance claim.

The `verify_attempt_observation` batch command reads one confirmed report
using an explicit `reference` (report ID, canonical payload digest and optional
source ID), `expected_scope`, `expected_original_artifact_digest`,
`expected_identity`, and `timeout_ms` (1–30000). The identity contains bounded
`attempt`, `candidate`, `intended_strategy`, `actual_artifact`, and `diagnosis`
strings. Only the strict `fabric.prior-failure.attempt-observation.v1` payload
with state `observed_failure` is accepted, and every field must match the
caller’s expectation. The response includes the receipt and reported
observation. Authority comes from the configured Reader and local outbox; the
original artifact digest is a bound report claim, not a rehash of unavailable
original bytes. A reported observation does not establish cause, verifier
execution, or an enforcement verdict.

To verify a confirmed application at a canonical authority, start batch mode
with `--canonical-reader ENDPOINT AUTHORITY CREDENTIAL_FILE` after the outbox
argument. The endpoint must be loopback or an authenticated loopback tunnel;
the private credential file must hold an independently provisioned reader
grant. Pin the expected canonical authority from trusted configuration. The
reader grant is separate from the Spindle forwarding credential.

```json
{"command":"verify_application","report_id":"edd65cef-e5aa-4f95-8ae6-6b30f9edb662"}
{"command":"read_application_parent","report_id":"edd65cef-e5aa-4f95-8ae6-6b30f9edb662"}
```

The adapter resolves the confirmed local receipt, checks the authenticated
response authority, origin, source and identity, then validates the application
carrier and its stored request digest. Parent lookup uses the verified child's
parent ID and a confirmed parent in the same owner outbox. This confines local
selection; a canonical reader grant covers its configured origins and is not a
per-parent access policy. A caller must retain the original artifact bytes to
independently check the returned original-byte digest.

`report_status.first_verified_read` is null until a successful exact read is
recorded. It is a local wall-clock sample inside the first successful recording
transaction, before commit. It does not claim the first actual visibility time,
commit/fsync time, or analytical projection visibility. Repeated reads still
verify content and preserve the original sample. Older v1 and v2 outboxes
migrate without fabricated times. Failed, missing or unauthorized reads do not
record success. The original raw artifact and canonical response are not retained
by the outbox.

The outbox can report that it is full, locked, or waiting for custody. Preserve
an unresolved outbox after lease expiry. Automatic replay uses the original
lease and stops at expiry. Inspect custody using the original origin and
report details before deciding how to recover. The outbox retains up to
4,096 distinct report IDs in a 16 MiB SQLite database. SQLite also needs
disk headroom for its rollback journal. After resolving all pending
reports, back up the completed receipt history before provisioning a new
outbox. Duplicate detection starts over in the new outbox.

Batch mode requires a Spindle that supports origin-qualified leases. If the
initial lease reply is lost before the client records it, Spindle can retain
an unused lease in its 128-generation budget until expiry. The client has
yet to accept a report at that point.

Configure canonical forwarding explicitly in the Spindle JSON configuration:

```json
"forwarding": {
  "endpoint": "127.0.0.1:48200",
  "credential_file": "/absolute/private/node-credential",
  "authority": "fabric-primary",
  "reclaim_confirmed": false
}
```

The endpoint must be a loopback TCP address, usually a local tunnel to the
receiver. The credential file must be a private owned regular file. The canonical
receiver must authorize the persistent `status.origin`; its authority binding
cannot change after configuration. Back up the whole custody directory, including
its origin, private lease key and allocation state.

Forwarding starts in shadow mode: `reclaim_confirmed` defaults to `false`, so
matching canonical receipts advance `status.canonical_through` while every local
payload remains retained. Reads and exports continue to use those local bytes.
Before enabling reclamation, verify backfill through a captured prefix and
compare canonical record IDs and original bytes with local data, including
restart, retry and readback behavior. Check that the canonical authority, origin
and contiguous prefix match the configured destination. Then set
`reclaim_confirmed` to `true` and restart Spindle. Previously confirmed records
become eligible immediately, even if there are no new observations to forward.

Forwarding uses one background worker and bounded batches. Reclamation requires
both explicit opt-in and matching durable confirmation. The separate
`status.reclaimed_through` reports actual local payload deletion;
`status.forwarding_error` exposes handoff or reclamation failures.
Reads, export and duplicate retries retrieve reclaimed bytes from Fabric through
bounded remote workers. An unavailable receiver produces an error, never false
EOF. Export preserves original JSON bytes and its captured logical frontier.
Without forwarding configuration, the local retention and refusal behavior
continues unchanged.


After any payload has been reclaimed, forwarding cannot be disabled or switched
to another authority. Roll back further deletion by setting `reclaim_confirmed`
to `false`, keeping canonical access configured for already reclaimed records.
Shadow mode can exhaust the local quota while verification is pending; its
confirmed prefix is preserved and does not imply payload reclamation.

## Local live metric cursor

The optional daemon socket `live_metrics_v1` operation exposes admitted Spindle
metrics in source record order to the same-UID local reader. It is disabled by
default. Set `FABRIC_LIVE_CURSOR_BYTES` to a decimal byte budget from 32768 to
1048576 to enable it; the value is carved from the configured hot-ring budget,
and startup rejects a value that leaves less than 4096 bytes for the existing
ring. The allocation is bounded to 128 retained metric entries and 8192 encoded
bytes per entry. Memory pressure clears the live queue and records the affected
metric positions.

For a fresh cursor, send `origin: null`, `epoch: null`, `after: 0`, a `count`
from 1 to 64, and `max_bytes` from 1024 to 32768. Once a trusted Spindle origin
has been observed, the response supplies that origin and a fresh process epoch;
continue with both values and `next_after`. Wrong origin, epoch, future position,
or invalid limits are rejected. The operation reports `epoch_start_after`,
`observed_through`, `oldest_retained`, `highest_lost`, and a `gap` with its reason.
Forwarded host metrics excluded by the collector are reported as filtered loss;
nonmetric source positions are not. A position equal
to the highest lost position is beyond that loss; the epoch boundary remains
separate. Nonmetric source records advance the observed position but are not
reported as lost metrics. An oversized retained row requires a larger page
budget; records too large to retain are reported as loss.

This is a volatile local view, not a durable custody or projection frontier.
Restart creates a new epoch. It does not cover host-only metrics or remote
readers, and the collector's polling cadence does not promise a latency bound.
When the cursor and a Spindle socket are configured and the regular collector
interval exceeds one second, the daemon also polls Spindle once per second.
These polls do not collect host metrics or run the periodic flush; backpressure
defers fast polls until a regular tick can service the existing flush and
retention work. The normal tick interval and `max_ticks` remain unchanged.
The CLI exposes the same view as `fabric --json live-metrics`. Resume with
`--origin ORIGIN --epoch EPOCH --after NEXT_AFTER`; `--count` and `--max-bytes`
set the bounded page size. The command returns the versioned CLI JSON envelope
and fails on a socket or cursor error; it does not query timestamp history.
By default it uses the regular daemon socket resolution: `FABRIC_RUNTIME_DIR`
when valid, then the default-data-directory XDG runtime location, otherwise the
storage layout's state directory. For a spindle-only daemon, which binds the
state directory regardless of `FABRIC_RUNTIME_DIR`, pass its existing socket
explicitly with `--socket /path/to/state/daemon.sock`.

The existing `hot_metrics` operation and its default budget remain available.
Rust consumers using `fabric-client` with its direct daemon-socket transport can
call `FabricClient::try_query_live_metrics` with the shared `LiveCursorRequest`.
The method enforces the requested response-byte limit and returns an error when
the socket or cursor is unavailable; it does not fall back to timestamp history.

## Elastic collector memory

The resident collector computes its default hot ring budget in bytes at
startup. It finds the smallest finite `memory.high` or `memory.max` in its
Linux cgroup v2 service and ancestor directories. It leaves
`ceil(limit / 4)` bytes as headroom and allocates one eighth of the remainder
to the ring, rounded down and clamped to the ring's supported range of
4 KiB through 32 MiB. If a finite limit is unavailable, the default is 32 MiB.
For a 256 MiB effective limit the default ring budget is 24 MiB.

The collector estimates each cgroup's working set by subtracting inactive file
pages from `memory.current`. If the inactive-file count is unavailable, it uses
the full current usage. It compares the result with the spendable portion of
that same cgroup. At or above that threshold it pauses optional
host sampling and releases the compressed hot query cache. It continues
processing local custody and attempts durable flushes. The unflushed metric
queue, staged Spindle prefix, in-flight writes, and durable storage keep their
existing ownership and recovery rules. The released cache may need to warm
again once pressure clears. The cgroup headroom formula is a policy for the
collector's optional work. It cannot reserve kernel memory for competing
processes.

At startup Spindle and Fabric Server reserve a quarter of the process's soft
`RLIMIT_NOFILE`, rounded up. They subtract the number of open descriptors,
including the directory scan itself, from the spendable count and cap admission
at the smaller of that result (with a minimum of one) and `max_connections`.
When the soft limit or descriptor count is unavailable, the configured cap still
bounds admission. A resource error while reading the descriptor count allows a
single connection trial. `spindle status` and the `fabric-server serve` readiness record
report the effective `connection_limit`.

On transient accept pressure, Spindle services its existing connections
before trying to accept again. Replies and deadlines release the occupied
descriptors. See [receiver resource pressure](canonical-custody.md#resource-pressure)
for Fabric Server's analytical admission and recovery behavior.
