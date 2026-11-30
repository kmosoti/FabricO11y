# Read-only retention preview

The storage pressure planner can evaluate a caller's budget and a bounded
inventory of local partition files. Name each candidate and classify all
evidence in each file through the applicable policy. The preview verifies
length and SHA-256 with an existing shared maintenance lock. An unknown file,
an incomplete classification, protected evidence, an active dependency, or a
pending publication blocks the entire partition. A preview keeps stale pending
markers and never creates a maintenance lock.

Callers can use the proposed candidate to evaluate a retention policy on
controlled data. A later protected eviction contract still needs an
authoritative mapping from evidence identities to physical partitions, an
archive backend owner, revalidation under an exclusive mutation fence, and a
durable record of availability changes.

[Retention architecture](../../docs/architecture.md) · [Staged reservation](D-0257-staged-compaction-reservation.md)
