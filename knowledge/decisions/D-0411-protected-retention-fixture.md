# D-0411 · Protected Retention Fixture

The disposable source, archive, and control directories use separate filesystems. The
controller's complete singleton mapping binds the source and partition inodes,
the original file identity, and the immutable archive version and digests. A
fresh process restores exact bytes to a private scratch directory and records the
verified mapping generation.

The controller and archive owner locks freeze the mapping, holds and archive
through the operation. The store maintenance lock protects the original file.
All three owners cooperate within the fixture. The executor syncs a complete
pending audit before unlink. It syncs the source directory before committing the
audit with a no-replace rename. Moving the reserved inode requires no second
allocation for the audit body.

On restart, the pending record identifies the same operation. If the exact
source remains, the executor requires current authorization. A new unheld
generation must obtain a new restore receipt before replacing the pending audit.
When the same partition is empty, the executor rechecks the held archive and
finishes the original audit. A substituted file or partition leaves the pending
record and archive in place.

## Model Correspondence

| TLA+ action | Fixture operation |
| --- | --- |
| Acquire and Release | Controller lock, archive lock, and exclusive store maintenance lock bracket the decision and mutation. |
| MutateAuthority and MutateInputs | Owner updates and file changes occur outside the held lock set. Mapping, pending publication, source identity and archive checks run inside it. |
| Restore | The separate verifier publishes and reopens the exact restored bytes under the owner locks. |
| Reserve and Unlink | The executor syncs the pending record, checks the current generation and holds, then unlinks the exact mapped entry. |
| SyncRemoval and Commit | The executor syncs the source directory and renames the pending record to the single audit name. |
| Crash | A lost process drops its locks. Before directory sync, the model allows either the empty partition or the original entry after a crash. |

The bounded model tracks one operation and three generations. It checks that
unlink requires a current grant, that absence has a durable intent or audit,
and that one audit requires a synced removal. The negative configuration
omits the action-time hold and generation check. The model assumes cooperative
owners and the stated sync semantics. The process fixtures exercise actual
unlink, restart and readback, and do not simulate power loss.

[Architecture](../../docs/architecture.md#protected-retention-fixture) ·
[TLA+ model](../../proofs/tla/retention/ProtectedEviction.tla) ·
[Missing-grant configuration](../../proofs/tla/retention/MissingGrantRecheck.cfg)
