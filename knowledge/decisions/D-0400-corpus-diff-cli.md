# D-0400: Caller-bound corpus dependency diff CLI

Date: 2026-11-28
Status: active
Added by: agent
Human ratified: false

Expose the existing bounded `fabric-corpus` selected dependency differential
through `fabric corpus diff`. Both portable inputs are explicit files and each
requires an independently caller-supplied expected SHA-256. The adapter opens
regular files without following symlinks, caps reads at the portable format
limit, parses typed revision/relation/group selectors, and emits JSON with both
verified digest claims, the selected dependency states, and the core
`unchanged`, `stale`, or `unknown` outcome.

The core comparator owns differential semantics and selector bounds. The CLI
does not infer a current head, chronology, authority, custody, or deletion from
omitted membership. Invalid digests, empty or excessive selectors, invalid
files, and portable import errors fail before JSON is emitted. A review should
revisit this boundary if callers need to select by corpus labels or retrieve
views from a service; those require separate trust and access contracts.
