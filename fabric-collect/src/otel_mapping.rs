//! Read-time selected semantic comparison for retained local Spindle records.
//! This is not an OTLP request, exporter, or general OTel adapter.
use fabric::observation::{self, Data, Level, MetricType, Outcome, StoredObservation};
use serde::Serialize;
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    InvalidRequest,
    Unavailable,
    Unsupported,
    InvalidRecord,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectionLoss {
    pub field: &'static str,
    pub class: &'static str,
}
#[derive(Debug, Serialize)]
pub struct SourceIdentity {
    pub origin: String,
    pub record_id: String,
    pub producer: String,
    pub generation: String,
    pub sequence: String,
    pub wire_version: u32,
    pub registry: String,
    pub context_run_id: String,
    pub resource: String,
}
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SelectedData {
    Log {
        severity_text: &'static str,
        body: String,
    },
    Gauge {
        name: String,
        unit: String,
        value: f64,
        reset: bool,
    },
    Span {
        trace_id: String,
        span_id: String,
        parent_span_id: Option<String>,
        service: String,
        name: String,
        duration_ns: String,
        outcome: &'static str,
    },
}
#[derive(Debug, Serialize)]
pub struct MappingReport {
    pub profile: &'static str,
    pub otel_specification: &'static str,
    pub semantic_conventions: &'static str,
    /// True only when read through the origin-bound local Spindle socket.
    pub custody_read: bool,
    pub source: SourceIdentity,
    /// Decimal string preserves the full unsigned value in JSON consumers.
    pub timestamp_unix_ns: String,
    pub projection_timestamp_ms: u64,
    pub timestamp_remainder_ns: u32,
    pub data: SelectedData,
    /// Loss relative to the existing local Fabric projection, not to this report.
    pub projection_losses: Vec<ProjectionLoss>,
}
/// Decode strictly and map only the explicitly selected version/kind combinations.
pub fn map_retained(origin: &str, record_id: u64, raw: &[u8]) -> Result<MappingReport, Refusal> {
    if origin.is_empty()
        || origin.len() > 128
        || origin.chars().any(char::is_control)
        || record_id == 0
        || record_id > i64::MAX as u64
        || raw.len() > observation::MAX_FRAME
    {
        return Err(Refusal::InvalidRequest);
    }
    let observation = observation::decode_versioned(raw).map_err(|_| Refusal::InvalidRecord)?;
    let data = match &observation {
        StoredObservation::V3(v) => match &v.data {
            Data::Log { level, message } => SelectedData::Log {
                severity_text: match level {
                    Level::Trace => "trace",
                    Level::Debug => "debug",
                    Level::Info => "info",
                    Level::Warn => "warn",
                    Level::Error => "error",
                },
                body: message.clone(),
            },
            Data::Metric {
                name,
                unit,
                value,
                metric_type: MetricType::Gauge,
                reset,
            } => SelectedData::Gauge {
                name: name.clone(),
                unit: unit.clone(),
                value: *value,
                reset: *reset,
            },
            _ => return Err(Refusal::Unsupported),
        },
        StoredObservation::V4(v) => match &v.data {
            Data::ServiceRequest {
                service,
                operation,
                duration_ns,
                status,
                ..
            } => SelectedData::Span {
                trace_id: v.span.trace_id.clone(),
                span_id: v.span.span_id.clone(),
                parent_span_id: v.span.parent_span_id.clone(),
                service: service.clone(),
                name: operation.clone(),
                duration_ns: duration_ns.to_string(),
                outcome: match status {
                    Outcome::Ok => "ok",
                    Outcome::Error => "error",
                    Outcome::Cancelled => "cancelled",
                },
            },
            _ => return Err(Refusal::Unsupported),
        },
        _ => return Err(Refusal::Unsupported),
    };
    let mut projection_losses = vec![
        ProjectionLoss {
            field: "registry",
            class: "not_directly_carried",
        },
        ProjectionLoss {
            field: "timestamp_ns",
            class: "unit_changed",
        },
    ];
    if observation.timestamp_ns() % 1_000_000 != 0 {
        projection_losses.push(ProjectionLoss {
            field: "timestamp_ns",
            class: "precision_reduced",
        });
    }
    if matches!(&data, SelectedData::Span { .. }) {
        projection_losses.push(ProjectionLoss {
            field: "data.duration_ns",
            class: "floating_point_unit_conversion",
        });
    }
    let identity = observation.identity();
    Ok(MappingReport {
        profile: "fabric.spindle-otel-semantic-subset.v1",
        otel_specification: "1.63.0",
        semantic_conventions: "1.37.0",
        custody_read: false,
        source: SourceIdentity {
            origin: origin.into(),
            record_id: record_id.to_string(),
            producer: identity.producer.clone(),
            generation: identity.generation.clone(),
            sequence: identity.sequence.to_string(),
            wire_version: observation.version(),
            registry: observation.registry().into(),
            context_run_id: observation
                .context()
                .ok_or(Refusal::InvalidRecord)?
                .run_id
                .clone(),
            resource: observation.resource().into(),
        },
        timestamp_unix_ns: observation.timestamp_ns().to_string(),
        projection_timestamp_ms: observation.timestamp_ns() / 1_000_000,
        timestamp_remainder_ns: (observation.timestamp_ns() % 1_000_000) as u32,
        data,
        projection_losses,
    })
}
/// Read exactly one retained record through the existing origin-bound local UDS.
pub fn read_retained(
    socket: &Path,
    origin: &str,
    record_id: u64,
) -> Result<MappingReport, Refusal> {
    if !socket.is_absolute()
        || origin.is_empty()
        || origin.len() > 128
        || origin.chars().any(char::is_control)
        || record_id == 0
        || record_id > i64::MAX as u64
    {
        return Err(Refusal::InvalidRequest);
    }
    let rows = fabric::spindle::transport::read_raw_for_origin_batch(
        socket,
        origin,
        record_id - 1,
        1,
        Instant::now() + Duration::from_secs(2),
    )
    .map_err(|_| Refusal::Unavailable)?;
    if rows.len() != 1 {
        return Err(Refusal::Unavailable);
    }
    let Some((id, raw)) = rows.into_iter().next() else {
        return Err(Refusal::Unavailable);
    };
    if id != record_id {
        return Err(Refusal::Unavailable);
    }
    let mut report = map_retained(origin, id, &raw)?;
    report.custody_read = true;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn v3(data: &str, time: u64) -> Vec<u8> {
        format!(r#"{{"version":3,"registry":"fabrico11y/3","identity":{{"producer":"p","generation":"g","sequence":1}},"timestamp_ns":{time},"resource":"host","context":{{"run_id":"00000000-0000-4000-8000-000000000001"}},"data":{data}}}"#).into_bytes()
    }
    #[test]
    fn selected_golden_reports_account_for_actual_projection_loss() {
        let log = v3(
            r#"{"kind":"log","level":"warn","message":"message"}"#,
            1_234_567,
        );
        let report = serde_json::to_value(map_retained("origin", 7, &log).unwrap()).unwrap();
        assert_eq!(report["source"]["origin"], "origin");
        assert_eq!(report["source"]["record_id"], "7");
        assert_eq!(report["source"]["producer"], "p");
        assert_eq!(report["source"]["generation"], "g");
        assert_eq!(report["source"]["sequence"], "1");
        assert_eq!(report["timestamp_unix_ns"], "1234567");
        assert_eq!(report["projection_timestamp_ms"], 1);
        assert_eq!(report["timestamp_remainder_ns"], 234567);
        assert_eq!(
            report["data"],
            serde_json::json!({"kind":"log","severity_text":"warn","body":"message"})
        );
        assert_eq!(
            report["projection_losses"],
            serde_json::json!([{"field":"registry","class":"not_directly_carried"},{"field":"timestamp_ns","class":"unit_changed"},{"field":"timestamp_ns","class":"precision_reduced"}])
        );
        let metric = v3(
            r#"{"kind":"metric","name":"latency","unit":"ms","value":2.5,"metric_type":"gauge","reset":false}"#,
            2_000_000,
        );
        let report = serde_json::to_value(map_retained("origin", 8, &metric).unwrap()).unwrap();
        assert_eq!(
            report["data"],
            serde_json::json!({"kind":"gauge","name":"latency","unit":"ms","value":2.5,"reset":false})
        );
        assert_eq!(report["projection_losses"].as_array().unwrap().len(), 2);
        let trace=br#"{"version":4,"registry":"fabrico11y/4","identity":{"producer":"p","generation":"g","sequence":3},"timestamp_ns":3456789,"resource":"host","context":{"run_id":"00000000-0000-4000-8000-000000000001"},"data":{"kind":"service_request","service":"api","operation":"get","duration_ns":1500000,"status":"error","trace_id":"11111111111111111111111111111111"},"span":{"trace_id":"11111111111111111111111111111111","span_id":"2222222222222222","parent_span_id":"3333333333333333"}}"#;
        let report = serde_json::to_value(map_retained("origin", 9, trace).unwrap()).unwrap();
        assert_eq!(report["data"]["parent_span_id"], "3333333333333333");
        assert_eq!(report["data"]["duration_ns"], "1500000");
        assert_eq!(
            report["projection_losses"][3],
            serde_json::json!({"field":"data.duration_ns","class":"floating_point_unit_conversion"})
        );
        let max_timestamp = v3(r#"{"kind":"log","level":"info","message":"m"}"#, u64::MAX);
        let report =
            serde_json::to_value(map_retained("origin", i64::MAX as u64, &max_timestamp).unwrap())
                .unwrap();
        assert_eq!(report["timestamp_unix_ns"], u64::MAX.to_string());
        assert_eq!(report["source"]["record_id"], i64::MAX.to_string());
        assert!(matches!(
            map_retained("origin", u64::MAX, &max_timestamp),
            Err(Refusal::InvalidRequest)
        ));
        let alternate = String::from_utf8(metric.clone())
            .unwrap()
            .replace("\"version\":3", "\"version\":5")
            .replace("fabrico11y/3", "fabrico11y/5")
            .into_bytes();
        assert!(matches!(
            map_retained("origin", 1, &alternate),
            Err(Refusal::Unsupported)
        ));
        let unsupported = v3(
            r#"{"kind":"metric","name":"counter","unit":"1","value":1,"metric_type":"counter","reset":false}"#,
            1,
        );
        assert!(matches!(
            map_retained("origin", 10, &unsupported),
            Err(Refusal::Unsupported)
        ));
        assert!(matches!(
            map_retained("origin", 0, &log),
            Err(Refusal::InvalidRequest)
        ));
        assert!(matches!(
            map_retained("origin", 1, b"{}"),
            Err(Refusal::InvalidRecord)
        ));
    }
}
