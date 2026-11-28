//! Authority checks for an issued frozen application snapshot.

use super::{
    Activation, Binding, Request, RetainedSource, read_issuer_roster, read_record_in_transaction,
    retained_source,
};
use fabric::observation::{self, Data};
use fabric_evidence::{
    ApplicationResult,
    durable_snapshot::{CaseEvidence, DurableSnapshot, read_case_measurement},
    evidence_manifest::{
        ClockProvenance, DigestAlgorithm, DigestClaim, DigestRepresentation, ImmutableReference,
        ProvenancedTime,
    },
    issuer::{FrozenSnapshotBinding, ReadRecord, RecordKind},
};
use rusqlite::Transaction;

fn application(frame: &RetainedSource) -> Result<ApplicationResult, String> {
    let observed = observation::decode_versioned(&frame.raw)
        .map_err(|_| "invalid retained application carrier")?;
    let Data::JsonLog { fields } = observed.data() else {
        return Err("invalid retained application carrier".into());
    };
    if fields.len() != 1 {
        return Err("invalid retained application carrier".into());
    }
    let payload = fields
        .get("fabrico11y.application_result.v1")
        .ok_or("unsupported retained application carrier")?;
    let json = serde_json::to_vec(payload).map_err(|_| "invalid retained application carrier")?;
    let result = ApplicationResult::decode_bounded(&json)
        .map_err(|_| "invalid retained application result")?;
    if result.scope().producer() != observed.identity().producer {
        return Err("retained application producer mismatch".into());
    }
    Ok(result)
}

fn cutoff_reference(receiver: &str, origin: &str) -> ImmutableReference {
    let source = format!("fabric-canonical-source-frontier-v1\0{receiver}\0{origin}");
    ImmutableReference {
        id: "canonical-source-frontier-v1".into(),
        digest: DigestClaim {
            algorithm: DigestAlgorithm::Sha256,
            representation: DigestRepresentation::ExactBytes,
            hex: super::super::digest(source.as_bytes()),
        },
    }
}

fn cutoff_time(observed: &observation::StoredObservation) -> ProvenancedTime {
    ProvenancedTime {
        unix_ms: (observed.timestamp_ns() / 1_000_000) as i64,
        clock: ClockProvenance {
            clock_id: "observation-timestamp".into(),
            source: observed.identity().producer.clone(),
            uncertainty_ms: None,
        },
    }
}

fn decode(body: &[u8]) -> Result<(FrozenSnapshotBinding, DurableSnapshot), String> {
    let binding =
        FrozenSnapshotBinding::decode(body).map_err(|_| "invalid frozen snapshot binding")?;
    let result = ApplicationResult::decode_bounded(&binding.snapshot_result)
        .map_err(|_| "invalid frozen snapshot application result")?;
    let snapshot = DurableSnapshot::from_result(result).map_err(|_| "invalid frozen snapshot")?;
    Ok((binding, snapshot))
}

pub(super) fn validate(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &Request,
    source: &RetainedSource,
) -> Result<String, String> {
    let (binding, frozen) = decode(&request.canonical_record)?;
    let (roster, receipt) = read_issuer_roster(
        tx,
        &peer.receiver,
        active,
        &peer.scope,
        &binding.roster_cluster,
        binding.roster_version,
    )?
    .ok_or("issued roster unavailable")?;
    let published_view = application(source)?
        .encode_bounded()
        .map_err(|_| "invalid retained frozen application encoding")?;
    let payload = frozen.payload();
    if receipt.ordinal > request.expected_frontier
        || receipt.roster_sha256 != binding.roster_record_sha256
        || roster.origin != request.source.origin
        || frozen.result().scope().origin() != roster.origin
        || frozen.result().scope().producer() != roster.producer
        || binding.snapshot_result != published_view
        || payload.definition != roster.definition
        || !payload.cases.iter().map(|case| &case.id).eq(&roster.cases)
    {
        return Err("frozen snapshot roster or carrier mismatch".into());
    }
    if payload.cutoff.ordinal >= request.source.source_id
        || payload.cutoff.source != cutoff_reference(&peer.receiver, &roster.origin)
    {
        return Err("invalid frozen source cutoff".into());
    }
    let cutoff = retained_source(tx, &roster.origin, payload.cutoff.ordinal)?;
    let observed = observation::decode_versioned(&cutoff.raw)
        .map_err(|_| "invalid retained cutoff observation")?;
    if payload.cutoff.time != cutoff_time(&observed) {
        return Err("frozen cutoff provenance mismatch".into());
    }
    if let Some(parent) = &binding.parent {
        if parent.ordinal >= request.expected_frontier.saturating_add(1) {
            return Err("frozen parent does not precede the new view".into());
        }
        let parent_record = read_record_in_transaction(
            tx,
            peer,
            active,
            &ReadRecord {
                kind: RecordKind::FrozenSnapshot,
                ordinal: parent.ordinal,
                receiver: peer.receiver.clone(),
                scope: peer.scope.clone(),
                restore_epoch: active.epoch,
                record_sha256: parent.record_sha256,
            },
        )?;
        let (prior_binding, prior) = decode(&parent_record.canonical_record)?;
        if prior_binding.roster_record_sha256 != binding.roster_record_sha256
            || frozen.validate_supplement(&prior).is_err()
        {
            return Err("frozen supplement differs from its issued parent".into());
        }
    }

    // Unknown cases remain explicitly reported as such. Hashes of known
    // cases are verified against the authorized retained canonical frames.
    let known = payload
        .cases
        .iter()
        .filter_map(|case| match &case.evidence {
            CaseEvidence::Known { reference } => Some((&case.id, reference)),
            CaseEvidence::Unknown { .. } => None,
        });
    for ((case_id, reference), proof) in known.zip(&binding.known_sources) {
        let id = reference
            .expected_source_id
            .filter(|id| id.get() <= payload.cutoff.ordinal)
            .ok_or("known case source is outside the cutoff")?;
        let retained = retained_source(tx, &roster.origin, id.get())?;
        if proof.raw_sha256 != retained.digest {
            return Err("frozen case source digest mismatch".into());
        }
        let result = application(&retained)?;
        frozen
            .match_case(case_id, &result, Some(id))
            .map_err(|_| "frozen case result identity mismatch")?;
        if read_case_measurement(&result, case_id, &roster.definition)
            .map_err(|_| "frozen case definition mismatch")?
            .is_none()
        {
            return Err("unsupported frozen case schema".into());
        }
    }
    Ok(frozen.result().report_id().to_owned())
}

#[cfg(test)]
pub(super) fn test_definition() -> fabric_evidence::durable_snapshot::Definition {
    use fabric_evidence::{durable_snapshot::Definition, snapshot::Aggregation};
    let reference = |id: &str, digit: &str| ImmutableReference {
        id: id.into(),
        digest: DigestClaim {
            algorithm: DigestAlgorithm::Sha256,
            representation: DigestRepresentation::ExactBytes,
            hex: digit.repeat(64),
        },
    };
    Definition {
        evaluator: reference("test-evaluator", "a"),
        configuration: reference("test-settings", "b"),
        unit: "count".into(),
        aggregation: Aggregation::Count,
    }
}
