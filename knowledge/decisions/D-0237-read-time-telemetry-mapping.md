# D-0237: Read-time selected telemetry mapping

The selected comparison is derived on demand from one origin-bound retained
Spindle record. It reports source identity and projection losses per record,
without migrating stored Parquet or changing the immutable observation wire.
This keeps a report reproducible while that exact custody record remains
available; it cannot promise a report after retention removes the record.

The first profile selects V3 text logs, V3 gauges, and V4 service requests.
Other kinds and versions are explicitly unsupported. It compares only named
semantic fields with OpenTelemetry specification v1.63.0 and semantic
conventions v1.37.0. It does not implement OTLP or synthesize data absent from
Fabric records. The selected mapping and projection precision are documented
in the architecture. Source fixtures require independent execution and review.
