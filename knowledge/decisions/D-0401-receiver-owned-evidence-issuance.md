# D-0401 · Receiver-owned evidence issuance

The qualification profile uses the native receiver's exclusive SQLite ledger
as the transaction boundary for the current grant, exact retained evidence,
scope frontier and resulting receipt. A separate store would introduce
another commit and recovery boundary for the retained bytes and recorded
frontier. Current exact read authorization gates replay before command lookup.

A physically allocated reserve in the same owner directory protects a measured
amount of raw custody capacity from issuer growth. A raw transaction can
consume the reserve after staging. The ledger preserves earlier receipts
after reserve loss or substitution, while new issuance requires the recorded
reserve identity. This scopes the allocation guarantee to the reserve.
Concurrent filesystem activity can still affect journal and commit outcomes.

Production activation depends on measured reservation and recovery limits.
The supported restore contract also needs explicit backup identity, operator
fencing of the prior instance and a distinct issuer epoch.

- [Architecture and activation boundary](../../docs/architecture.md#scoped-evidence-issuance)
