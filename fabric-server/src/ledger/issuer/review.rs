//! Verifies review attribution and causal inputs in the issuer transaction.

use super::{Activation, Binding, Request, RetainedSource, read_record_in_transaction};
use fabric::observation::{self, Data};
use fabric_colloquium::{PrincipalId, Protocol, portable::decode_contribution};
use fabric_evidence::issuer::{ReadRecord, RecordKind};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

const MAX_REVIEW_RECORDS: usize = 64;
const MAX_REVIEW_HEADS: usize = 16;
const CARRIER_KEY: &str = "fabrico11y.review_contribution.v1";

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

fn review_protocol(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
) -> Result<Protocol, String> {
    let mut query = tx
        .prepare(
            "SELECT ordinal,CASE WHEN length(record_sha256)=32 THEN record_sha256 END,
         CASE WHEN length(CAST(object_id AS BLOB))=64 THEN object_id END
         FROM issuer_record WHERE epoch=?1 AND scope=?2 AND kind=6
         ORDER BY ordinal LIMIT ?3",
        )
        .map_err(super::err)?;
    let records = query
        .query_map(
            params![active.epoch, peer.scope, MAX_REVIEW_RECORDS + 1],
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
    let mut protocol = Protocol::new(MAX_REVIEW_RECORDS, MAX_REVIEW_HEADS)
        .map_err(|_| "invalid issuer review limits")?;
    for (ordinal, digest, object_id) in records {
        let previous = read_record_in_transaction(
            tx,
            peer,
            active,
            &ReadRecord {
                kind: RecordKind::ReviewContribution,
                ordinal,
                receiver: peer.receiver.clone(),
                scope: peer.scope.clone(),
                restore_epoch: active.epoch,
                record_sha256: digest
                    .try_into()
                    .map_err(|_| "invalid issuer review record identity")?,
            },
        )?;
        let contribution = decode_contribution(&previous.canonical_record)
            .map_err(|_| "invalid issued review contribution")?;
        if hex(&contribution.id.0) != object_id {
            return Err("issued review contribution identity mismatch".into());
        }
        protocol
            .append(contribution)
            .map_err(|_| "invalid issued review history")?;
    }
    Ok(protocol)
}

pub(super) fn validate(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &Request,
    source: &RetainedSource,
) -> Result<String, String> {
    let contribution = decode_contribution(&request.canonical_record)
        .map_err(|_| "invalid review contribution")?;
    let attribution: Option<(Vec<u8>,Vec<u8>)> = tx.query_row(
        "SELECT review_actor,review_team FROM issuer_principal WHERE epoch=?1 AND principal=?2
         AND scope=?3 AND generation=?4 AND active=1 AND length(review_actor)=32 AND length(review_team)=32",
        params![active.epoch,peer.principal,peer.scope,peer.credential_generation],
        |r| Ok((r.get(0)?,r.get(1)?)),
    ).optional().map_err(super::err)?;
    let (actor, team) = attribution.ok_or("issuer request denied")?;
    if contribution.actor.0 != actor.as_slice()
        || contribution.principal != principal_id(peer)
        || contribution.team.is_none_or(|id| id.0 != team.as_slice())
    {
        return Err("review contribution attribution mismatch".into());
    }
    let observed = observation::decode_versioned(&source.raw)
        .map_err(|_| "invalid retained review carrier")?;
    let Data::JsonLog { fields } = observed.data() else {
        return Err("invalid retained review carrier".into());
    };
    let expected = hex(&request.canonical_record);
    if fields.len() != 1
        || fields.get(CARRIER_KEY).and_then(|value| value.as_str()) != Some(expected.as_str())
    {
        return Err("retained review contribution mismatch".into());
    }
    let object_id = hex(&contribution.id.0);
    review_protocol(tx, peer, active)?
        .append(contribution)
        .map_err(|_| "review contribution is incompatible with the issued history")?;
    Ok(object_id)
}
