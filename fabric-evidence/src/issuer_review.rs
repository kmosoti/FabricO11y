//! Canonical claims for the review issuer. The receiver resolves every
//! reference against issued records before admitting any of these claims.

use crate::issuer::{Error, MAX_RECORD_BYTES, ReadRecord, Receipt, RecordKind, RecordReadback};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

pub const MAX_HANDOFF_RECORDS: usize = 64;
pub const MAX_HANDOFF_BYTES: usize = 5 * 1024 * 1024;

/// A portable claim graph. Its records acquire no authority until `verify_handoff`
/// re-reads every exact receipt through the receiver's currently authorized API.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewHandoff {
    pub version: u8,
    pub receiver: String,
    pub scope: String,
    pub restore_epoch: u64,
    pub initial: IssuedRef,
    pub supplement: IssuedRef,
    pub decision: IssuedRef,
    pub records: Vec<RecordReadback>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// A verified historical selection at an explicit issued decision ordinal.
pub struct VerifiedReviewHandoff {
    handoff: ReviewHandoff,
    initial: crate::issuer::FrozenSnapshotBinding,
    supplement: crate::issuer::FrozenSnapshotBinding,
    seals: Vec<ReviewSeal>,
    decision: ProposalAcceptance,
}

impl VerifiedReviewHandoff {
    pub fn handoff(&self) -> &ReviewHandoff {
        &self.handoff
    }

    pub fn initial(&self) -> &crate::issuer::FrozenSnapshotBinding {
        &self.initial
    }

    pub fn supplement(&self) -> &crate::issuer::FrozenSnapshotBinding {
        &self.supplement
    }

    pub fn seals(&self) -> &[ReviewSeal] {
        &self.seals
    }

    pub fn as_of_issuer_ordinal(&self) -> u64 {
        self.handoff.decision.ordinal
    }

    pub fn selected_decision(&self) -> &ProposalAcceptance {
        &self.decision
    }
}

pub fn export_handoff(handoff: &ReviewHandoff) -> Result<Vec<u8>, Error> {
    if handoff.records.len() > MAX_HANDOFF_RECORDS
        || handoff
            .records
            .iter()
            .any(|r| r.canonical_record.len() > MAX_RECORD_BYTES)
    {
        return Err(Error::Invalid);
    }
    let bytes = serde_json::to_vec(handoff).map_err(|_| Error::Invalid)?;
    if bytes.len() > MAX_HANDOFF_BYTES {
        return Err(Error::Invalid);
    }
    Ok(bytes)
}

/// Imported bytes are only candidate claims. The callback must perform the
/// existing receiver read using the active principal's credential and grant.
pub fn verify_handoff(
    bytes: &[u8],
    expected_digest: [u8; 32],
    mut authorized_read: impl FnMut(ReadRecord) -> Result<RecordReadback, Error>,
) -> Result<VerifiedReviewHandoff, Error> {
    if bytes.len() > MAX_HANDOFF_BYTES || <[u8; 32]>::from(Sha256::digest(bytes)) != expected_digest
    {
        return Err(Error::Invalid);
    }
    let handoff: ReviewHandoff = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    if export_handoff(&handoff)? != bytes
        || handoff.version != 1
        || handoff.restore_epoch == 0
        || handoff.initial.ordinal == 0
        || handoff.initial.ordinal >= handoff.supplement.ordinal
        || handoff.supplement.ordinal >= handoff.decision.ordinal
    {
        return Err(Error::Invalid);
    }
    let records = &handoff.records;
    let mut prior_ordinal = 0;
    for claimed in records {
        let receipt = &claimed.receipt;
        if receipt.receiver != handoff.receiver
            || receipt.scope != handoff.scope
            || receipt.restore_epoch != handoff.restore_epoch
            || receipt.ordinal <= prior_ordinal
            || receipt.ordinal > handoff.decision.ordinal
            || receipt.record_sha256 != <[u8; 32]>::from(Sha256::digest(&claimed.canonical_record))
        {
            return Err(Error::Invalid);
        }
        prior_ordinal = receipt.ordinal;
    }
    let initial = crate::issuer::FrozenSnapshotBinding::decode(
        &find_readback(records, &handoff.initial, RecordKind::FrozenSnapshot)?.canonical_record,
    )?;
    let supplement = crate::issuer::FrozenSnapshotBinding::decode(
        &find_readback(records, &handoff.supplement, RecordKind::FrozenSnapshot)?.canonical_record,
    )?;
    if initial.parent.is_some()
        || supplement.parent.as_ref().is_none_or(|p| {
            p.ordinal != handoff.initial.ordinal || p.record_sha256 != handoff.initial.record_sha256
        })
    {
        return Err(Error::Invalid);
    }
    let mut seals = Vec::new();
    for record in records {
        let this = IssuedRef::from(&record.receipt);
        let earlier = |reference: &IssuedRef, kind: RecordKind| {
            if handoff.supplement.ordinal < reference.ordinal && reference.ordinal < this.ordinal {
                find_readback(records, reference, kind)
            } else {
                Err(Error::Invalid)
            }
        };
        match record.receipt.kind {
            RecordKind::FrozenSnapshot if this == handoff.initial || this == handoff.supplement => {
            }
            RecordKind::ReviewContribution => {
                let contribution: ReviewContribution = decode(&record.canonical_record)?;
                if contribution.snapshot != handoff.supplement
                    || this.ordinal <= handoff.supplement.ordinal
                {
                    return Err(Error::Invalid);
                }
            }
            RecordKind::ReviewSeal => {
                let seal: ReviewSeal = decode(&record.canonical_record)?;
                if seal.snapshot != handoff.supplement
                    || !seal.objections.iter().all(|r| seal.inputs.contains(r))
                {
                    return Err(Error::Invalid);
                }
                if let Some(previous) = &seal.previous {
                    earlier(previous, RecordKind::ReviewSeal)?;
                }
                for input in &seal.inputs {
                    earlier(input, RecordKind::ReviewContribution)?;
                }
                seals.push(seal);
            }
            RecordKind::ProposalAcceptance => {
                let decision: ProposalAcceptance = decode(&record.canonical_record)?;
                let seal: ReviewSeal =
                    decode(&earlier(&decision.seal, RecordKind::ReviewSeal)?.canonical_record)?;
                if decision.snapshot != handoff.supplement
                    || !seal.inputs.contains(&decision.proposal)
                {
                    return Err(Error::Invalid);
                }
                if let Some(previous) = &decision.previous {
                    earlier(previous, RecordKind::ProposalAcceptance)?;
                }
            }
            _ => return Err(Error::Invalid),
        }
    }
    let decision = decode(
        &find_readback(records, &handoff.decision, RecordKind::ProposalAcceptance)?
            .canonical_record,
    )?;
    for claimed in records {
        let receipt = &claimed.receipt;
        let request = ReadRecord {
            kind: receipt.kind,
            ordinal: receipt.ordinal,
            receiver: handoff.receiver.clone(),
            scope: handoff.scope.clone(),
            restore_epoch: handoff.restore_epoch,
            record_sha256: receipt.record_sha256,
        };
        if authorized_read(request)? != *claimed {
            return Err(Error::Invalid);
        }
    }
    Ok(VerifiedReviewHandoff {
        handoff,
        initial,
        supplement,
        seals,
        decision,
    })
}

fn find_readback<'a>(
    records: &'a [RecordReadback],
    reference: &IssuedRef,
    kind: RecordKind,
) -> Result<&'a RecordReadback, Error> {
    let index = records
        .binary_search_by_key(&reference.ordinal, |r| r.receipt.ordinal)
        .map_err(|_| Error::Invalid)?;
    let record = &records[index];
    if record.receipt.kind != kind || record.receipt.record_sha256 != reference.record_sha256 {
        return Err(Error::Invalid);
    }
    Ok(record)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IssuedRef {
    pub ordinal: u64,
    pub record_sha256: [u8; 32],
}

impl From<&Receipt> for IssuedRef {
    fn from(receipt: &Receipt) -> Self {
        Self {
            ordinal: receipt.ordinal,
            record_sha256: receipt.record_sha256,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewContribution {
    pub snapshot: IssuedRef,
    pub contribution: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSeal {
    pub snapshot: IssuedRef,
    pub previous: Option<IssuedRef>,
    pub sequence: u8,
    pub inputs: Vec<IssuedRef>,
    pub objections: Vec<IssuedRef>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalAcceptance {
    pub snapshot: IssuedRef,
    pub previous: Option<IssuedRef>,
    pub seal: IssuedRef,
    pub proposal: IssuedRef,
}

pub fn encode<T: Serialize>(record: &T) -> Result<Vec<u8>, Error> {
    let bytes = serde_json::to_vec(record).map_err(|_| Error::Invalid)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(Error::Invalid);
    }
    Ok(bytes)
}

pub fn decode<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<T, Error> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(Error::Invalid);
    }
    let record = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    if encode(&record)? != bytes {
        return Err(Error::Invalid);
    }
    Ok(record)
}
