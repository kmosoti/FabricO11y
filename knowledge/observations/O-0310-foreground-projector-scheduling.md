# Foreground-aware canonical projection scheduling

The baseline SQLite server now brackets each canonical storage request with a
foreground activity ticket. The ticket starts before fair admission and remains
live through release of the canonical connection and admission guard. The
background projector samples a generation before and after the in-flight count;
a matching generation with a zero count is the idle observation. Sequence-cst
ordering makes the middle count load the linearization point for that check.

The projector only attempts its bounded canonical replay after one 25 ms quiet
interval. It uses nonblocking acquisition of the same fair admission queue and
SQLite connection, checks activity again after both acquisitions, and releases
both guards before applying rows to Parquet. A replay remains bounded to 8,192
rows or 8 MiB. A foreground request starting after the final idle observation may
wait behind the one replay already started; an in-flight SQLite replay is not
preempted.

This policy can defer analytical visibility during sustained canonical activity.
Canonical custody remains authoritative and the existing original-byte readback
path and 500 ms admission deadline are unchanged. The projector retries after a
later quiet interval, but this code-level observation establishes no maximum
projection lag, throughput, or latency improvement. The focused in-file catch-up
test was added with this change but was not executed in this source-only review.
