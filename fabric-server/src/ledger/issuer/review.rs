//! Resolves review attribution, boundaries and decisions in the issuer transaction.

use super::{Activation, Binding, Request, RetainedSource, read_record_in_transaction};
use fabric::observation::{self, Data};
use fabric_colloquium::{
    ContributionId, Kind, PrincipalId, Protocol, ReviewProfile, ReviewSession,
    portable::decode_contribution,
};
use fabric_evidence::{
    issuer::{ReadRecord, RecordKind, RecordReadback},
    issuer_review::{self, IssuedRef, ProposalAcceptance, ReviewContribution, ReviewSeal},
};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_REVIEW_RECORDS: usize = 64;
const MAX_REVIEW_HEADS: usize = 16;
const MAX_REOPENINGS: u8 = 8;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn principal_id(peer: &Binding) -> PrincipalId {
    let identity = format!(
        "fabric-review-principal-v1\0{}\0{}\0{}",
        peer.receiver, peer.scope, peer.principal
    );
    PrincipalId(Sha256::digest(identity.as_bytes()).into())
}

fn snapshot_key(snapshot: &IssuedRef) -> String {
    format!("{}:{}", snapshot.ordinal, hex(&snapshot.record_sha256))
}

fn read(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    kind: RecordKind,
    reference: &IssuedRef,
) -> Result<RecordReadback, String> {
    if !(1..=i64::MAX as u64).contains(&reference.ordinal) {
        return Err("invalid issued review reference".into());
    }
    read_record_in_transaction(
        tx,
        peer,
        active,
        &ReadRecord {
            kind,
            ordinal: reference.ordinal,
            receiver: peer.receiver.clone(),
            scope: peer.scope.clone(),
            restore_epoch: active.epoch,
            record_sha256: reference.record_sha256,
        },
    )
}

fn resolve_snapshot(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &Request,
    snapshot: &IssuedRef,
) -> Result<(), String> {
    if snapshot.ordinal > request.expected_frontier {
        return Err("issued snapshot does not precede review".into());
    }
    read(tx, peer, active, RecordKind::FrozenSnapshot, snapshot)?;
    Ok(())
}

fn verify_carrier(source: &RetainedSource, body: &[u8], key: &str) -> Result<(), String> {
    let observed = observation::decode_versioned(&source.raw)
        .map_err(|_| "invalid retained review carrier")?;
    let Data::JsonLog { fields } = observed.data() else {
        return Err("invalid retained review carrier".into());
    };
    if fields.len() != 1
        || fields.get(key).and_then(|v| v.as_str()).map(str::as_bytes) != Some(body)
    {
        return Err("retained review record mismatch".into());
    }
    Ok(())
}

fn record_identity(ordinal: u64, digest: Vec<u8>) -> Result<IssuedRef, String> {
    Ok(IssuedRef {
        ordinal,
        record_sha256: digest
            .try_into()
            .map_err(|_| "invalid issued review record digest")?,
    })
}

struct History {
    protocol: Protocol,
    records: Vec<(IssuedRef, ContributionId)>,
    objections: Vec<IssuedRef>,
    scope_total: usize,
}

impl History {
    fn references(&self) -> impl Iterator<Item = &IssuedRef> {
        self.records.iter().map(|(reference, _)| reference)
    }

    fn inputs(&self) -> BTreeSet<ContributionId> {
        self.records.iter().map(|(_, id)| *id).collect()
    }
}

fn review_history(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    snapshot: &IssuedRef,
    cutoff: u64,
) -> Result<History, String> {
    let mut query = tx
        .prepare(
            "SELECT ordinal,CASE WHEN typeof(record_sha256)='blob' AND octet_length(record_sha256)=32 THEN record_sha256 END,
         CASE WHEN typeof(object_id)='text' AND octet_length(object_id)=64 THEN object_id END
         FROM issuer_record WHERE epoch=?1 AND scope=?2 AND kind=6 AND ordinal<=?3
         ORDER BY ordinal LIMIT ?4",
        )
        .map_err(super::err)?;
    let records = query
        .query_map(
            params![active.epoch, peer.scope, cutoff, MAX_REVIEW_RECORDS + 1],
            |r| {
                Ok((
                    r.get::<_, u64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .map_err(super::err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(super::err)?;
    if records.len() > MAX_REVIEW_RECORDS {
        return Err("issuer review capacity exhausted".into());
    }
    let mut history = History {
        protocol: Protocol::new(MAX_REVIEW_RECORDS, MAX_REVIEW_HEADS)
            .map_err(|_| "invalid issuer review limits")?,
        records: Vec::with_capacity(records.len()),
        objections: Vec::new(),
        scope_total: records.len(),
    };
    for (ordinal, digest, object_id) in records {
        let reference = record_identity(ordinal, digest)?;
        let previous = read(tx, peer, active, RecordKind::ReviewContribution, &reference)?;
        let binding: ReviewContribution = issuer_review::decode(&previous.canonical_record)
            .map_err(|_| "invalid issued review contribution")?;
        let contribution = decode_contribution(&binding.contribution)
            .map_err(|_| "invalid issued review contribution")?;
        if hex(&contribution.id.0) != object_id || binding.snapshot.ordinal >= ordinal {
            return Err("issued review contribution identity mismatch".into());
        }
        if &binding.snapshot != snapshot {
            continue;
        }
        let id = contribution.id;
        if matches!(&contribution.kind, Kind::Custom { namespace, name }
            if namespace == "fabric.review.v1" && name == "objection")
        {
            history.objections.push(reference.clone());
        }
        history
            .protocol
            .append(contribution)
            .map_err(|_| "invalid issued review history")?;
        history.records.push((reference, id));
    }
    Ok(history)
}

fn latest(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    kind: RecordKind,
    snapshot: &IssuedRef,
) -> Result<Option<IssuedRef>, String> {
    tx.query_row(
        "SELECT ordinal,CASE WHEN typeof(record_sha256)='blob' AND octet_length(record_sha256)=32 THEN record_sha256 END
         FROM issuer_record WHERE epoch=?1 AND scope=?2 AND kind=?3 AND object_id=?4
         ORDER BY ordinal DESC LIMIT 1",
        params![active.epoch, peer.scope, kind.tag(), snapshot_key(snapshot)],
        |r| Ok((r.get::<_, u64>(0)?, r.get::<_, Vec<u8>>(1)?)),
    )
    .optional()
    .map_err(super::err)?
    .map(|(ordinal, digest)| record_identity(ordinal, digest))
    .transpose()
}

pub(super) fn validate(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &Request,
    source: &RetainedSource,
) -> Result<String, String> {
    let binding: ReviewContribution = issuer_review::decode(&request.canonical_record)
        .map_err(|_| "invalid review contribution binding")?;
    let contribution =
        decode_contribution(&binding.contribution).map_err(|_| "invalid review contribution")?;
    let attribution: Option<(Vec<u8>, Vec<u8>)> = tx
        .query_row(
            "SELECT review_actor,review_team FROM issuer_principal WHERE epoch=?1 AND principal=?2
         AND scope=?3 AND generation=?4 AND active=1
         AND typeof(review_actor)='blob' AND octet_length(review_actor)=32
         AND typeof(review_team)='blob' AND octet_length(review_team)=32",
            params![
                active.epoch,
                peer.principal,
                peer.scope,
                peer.credential_generation
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(super::err)?;
    let (actor, team) = attribution.ok_or("issuer request denied")?;
    if contribution.actor.0 != actor.as_slice()
        || contribution.principal != principal_id(peer)
        || contribution.team.is_none_or(|id| id.0 != team.as_slice())
    {
        return Err("review contribution attribution mismatch".into());
    }
    verify_carrier(
        source,
        &request.canonical_record,
        "fabrico11y.review_contribution.v2",
    )?;
    resolve_snapshot(tx, peer, active, request, &binding.snapshot)?;
    let object_id = hex(&contribution.id.0);
    let mut history = review_history(
        tx,
        peer,
        active,
        &binding.snapshot,
        request.expected_frontier,
    )?;
    if history.scope_total == MAX_REVIEW_RECORDS {
        return Err("issuer review capacity exhausted".into());
    }
    history
        .protocol
        .append(contribution)
        .map_err(|_| "review contribution is incompatible with the issued history")?;
    Ok(object_id)
}

pub(super) fn validate_seal(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &Request,
    source: &RetainedSource,
) -> Result<String, String> {
    let seal: ReviewSeal =
        issuer_review::decode(&request.canonical_record).map_err(|_| "invalid review seal")?;
    verify_carrier(
        source,
        &request.canonical_record,
        "fabrico11y.review_seal.v1",
    )?;
    resolve_snapshot(tx, peer, active, request, &seal.snapshot)?;
    if seal.sequence > MAX_REOPENINGS
        || latest(tx, peer, active, RecordKind::ReviewSeal, &seal.snapshot)? != seal.previous
    {
        return Err("stale review seal or reopen budget exhausted".into());
    }
    let history = review_history(tx, peer, active, &seal.snapshot, request.expected_frontier)?;
    if !history.references().eq(&seal.inputs)
        || history.objections != seal.objections
        || history.protocol.proposal_heads().is_empty()
    {
        return Err("review seal does not retain the issued inputs and objections".into());
    }

    let profile = ReviewProfile::new(
        MAX_REVIEW_RECORDS * (usize::from(MAX_REOPENINGS) + 1),
        usize::from(MAX_REOPENINGS),
    )
    .map_err(|_| "invalid issuer review limits")?;
    let mut session = ReviewSession::new(profile);
    if let Some(previous) = &seal.previous {
        let stored = read(tx, peer, active, RecordKind::ReviewSeal, previous)?;
        let prior: ReviewSeal = issuer_review::decode(&stored.canonical_record)
            .map_err(|_| "invalid issued review seal")?;
        let prior_history = review_history(tx, peer, active, &seal.snapshot, previous.ordinal - 1)?;
        if prior.snapshot != seal.snapshot
            || prior.sequence.checked_add(1) != Some(seal.sequence)
            || !prior_history.references().eq(&prior.inputs)
            || prior_history.objections != prior.objections
            || prior.inputs == seal.inputs
        {
            return Err("invalid review reopening".into());
        }
        session
            .seal(&prior_history.protocol, &prior_history.inputs())
            .map_err(|_| "invalid prior review boundary")?;
        session
            .reopen(&history.protocol, &history.inputs())
            .map_err(|_| "invalid reopened review boundary")?;
    } else {
        if seal.sequence != 0 {
            return Err("invalid initial review sequence".into());
        }
        session
            .seal(&history.protocol, &history.inputs())
            .map_err(|_| "invalid initial review boundary")?;
    }
    Ok(snapshot_key(&seal.snapshot))
}

pub(super) fn validate_acceptance(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &Request,
    source: &RetainedSource,
) -> Result<String, String> {
    let decision: ProposalAcceptance = issuer_review::decode(&request.canonical_record)
        .map_err(|_| "invalid proposal acceptance")?;
    verify_carrier(
        source,
        &request.canonical_record,
        "fabrico11y.proposal_acceptance.v1",
    )?;
    resolve_snapshot(tx, peer, active, request, &decision.snapshot)?;
    if latest(tx, peer, active, RecordKind::ReviewSeal, &decision.snapshot)?.as_ref()
        != Some(&decision.seal)
        || latest(
            tx,
            peer,
            active,
            RecordKind::ProposalAcceptance,
            &decision.snapshot,
        )? != decision.previous
    {
        return Err("stale proposal acceptance".into());
    }
    if let Some(previous) = &decision.previous {
        let stored = read(tx, peer, active, RecordKind::ProposalAcceptance, previous)?;
        let prior: ProposalAcceptance = issuer_review::decode(&stored.canonical_record)
            .map_err(|_| "invalid issued proposal acceptance")?;
        if prior.snapshot != decision.snapshot || prior.seal.ordinal >= decision.seal.ordinal {
            return Err("review boundary already decided".into());
        }
    }
    let stored = read(tx, peer, active, RecordKind::ReviewSeal, &decision.seal)?;
    let seal: ReviewSeal = issuer_review::decode(&stored.canonical_record)
        .map_err(|_| "invalid issued review seal")?;
    let history = review_history(
        tx,
        peer,
        active,
        &decision.snapshot,
        request.expected_frontier,
    )?;
    if seal.snapshot != decision.snapshot
        || !history.references().eq(&seal.inputs)
        || history.objections != seal.objections
    {
        return Err("review inputs changed after sealing".into());
    }
    if !history.records.iter().any(|(reference, id)| {
        *reference == decision.proposal && history.protocol.proposal_heads().contains(id)
    }) {
        return Err("acceptance does not select a sealed proposal head".into());
    }
    Ok(snapshot_key(&decision.snapshot))
}
