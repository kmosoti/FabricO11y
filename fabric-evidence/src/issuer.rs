//! Pure corpus record commit decision. All authentication,
//! durable grant reads, receipt lookup, and atomic commit belong to the adapter.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_ID: usize = 128;
pub const MAX_RECORD_BYTES: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub receiver: String,
    pub scope: String,
    pub restore_epoch: u64,
    pub principal: String,
    pub credential_generation: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub binding: Binding,
    pub active: bool,
    pub submit_corpus: bool,
    pub freeze_snapshot: bool,
    pub write_review: bool,
    pub seal_review: bool,
    pub accept_review: bool,
    pub disclose_receipts: bool,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Revision,
    Relation,
    Attestation,
    FrozenSnapshot,
    ReviewContribution,
    ReviewSeal,
    ProposalAcceptance,
}
impl RecordKind {
    pub fn tag(self) -> u8 {
        match self {
            Self::Revision => 1,
            Self::Relation => 2,
            Self::Attestation => 3,
            Self::FrozenSnapshot => 5,
            Self::ReviewContribution => 6,
            Self::ReviewSeal => 7,
            Self::ProposalAcceptance => 8,
        }
    }
}

/// Frozen-view bindings are claims until a transactional adapter resolves every
/// referenced issued roster, parent and retained raw source under the same scope.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotParent {
    pub ordinal: u64,
    pub record_sha256: [u8; 32],
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnownSource {
    pub case_id: String,
    pub raw_sha256: [u8; 32],
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenSnapshotBinding {
    pub roster_cluster: String,
    pub roster_version: u64,
    pub roster_record_sha256: [u8; 32],
    pub parent: Option<SnapshotParent>,
    pub known_sources: Vec<KnownSource>,
    pub snapshot_result: Vec<u8>,
}
impl FrozenSnapshotBinding {
    fn validate(&self) -> Result<(), Error> {
        if !valid(&self.roster_cluster)
            || self.roster_version == 0
            || self.roster_version > i64::MAX as u64
            || self.known_sources.len() > crate::durable_snapshot::MAX_DURABLE_CASES
            || self
                .parent
                .as_ref()
                .is_some_and(|p| p.ordinal == 0 || p.ordinal > i64::MAX as u64)
        {
            return Err(Error::Invalid);
        }
        let result = crate::ApplicationResult::decode_bounded(&self.snapshot_result)
            .map_err(|_| Error::Invalid)?;
        if result.encode_bounded().map_err(|_| Error::Invalid)? != self.snapshot_result {
            return Err(Error::Invalid);
        }
        let snapshot = crate::durable_snapshot::DurableSnapshot::from_result(result)
            .map_err(|_| Error::Invalid)?;
        if snapshot.result().parent_report_id().is_some() != self.parent.is_some() {
            return Err(Error::Invalid);
        }
        let mut expected = snapshot
            .payload()
            .cases
            .iter()
            .filter(|case| {
                matches!(
                    &case.evidence,
                    crate::durable_snapshot::CaseEvidence::Known { .. }
                )
            })
            .map(|case| case.id.as_str());
        for source in &self.known_sources {
            if !valid(&source.case_id) || expected.next() != Some(source.case_id.as_str()) {
                return Err(Error::Invalid);
            }
        }
        if expected.next().is_some() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| Error::Invalid)?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(Error::Invalid);
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        if value.encode()? != bytes {
            return Err(Error::Invalid);
        }
        Ok(value)
    }
}

/// Identity and digest of the full, original, retained canonical source row.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedSource {
    pub origin: String,
    pub source_id: u64,
    pub sha256: [u8; 32],
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub kind: RecordKind,
    pub receiver: String,
    pub scope: String,
    pub restore_epoch: u64,
    pub command_id: String,
    pub expected_frontier: u64,
    pub canonical_record: Vec<u8>,
    pub source: RetainedSource,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRecord {
    pub kind: RecordKind,
    pub ordinal: u64,
    pub receiver: String,
    pub scope: String,
    pub restore_epoch: u64,
    pub record_sha256: [u8; 32],
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordReadback {
    pub receipt: Receipt,
    pub canonical_record: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prior {
    pub request_digest: [u8; 32],
    pub ordinal: u64,
}
/// Stable key within one receiver, scope and issuer epoch. Regrant can
/// authorize the same principal to recover a result across credential rotations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceiptKey<'a> {
    pub receiver: &'a str,
    pub scope: &'a str,
    pub restore_epoch: u64,
    pub principal: &'a str,
    pub command_id: &'a str,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub kind: RecordKind,
    pub receiver: String,
    pub scope: String,
    pub restore_epoch: u64,
    pub principal: String,
    pub command_id: String,
    pub ordinal: u64,
    pub record_sha256: [u8; 32],
    pub policy_sha256: [u8; 32],
    pub source: RetainedSource,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Replay(Prior),
    Commit {
        request_digest: [u8; 32],
        ordinal: u64,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Denied,
    Invalid,
    Conflict,
    StaleFrontier,
    Overflow,
    ReceiptUnavailable,
    InconsistentReceipt,
}

fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ID
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}
fn digest(request: &Request, principal: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"fabric-corpus-issuer-command-v1\0");
    for value in [
        request.receiver.as_str(),
        request.scope.as_str(),
        request.command_id.as_str(),
        request.source.origin.as_str(),
        principal,
    ] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    hash.update([request.kind.tag()]);
    hash.update(request.restore_epoch.to_be_bytes());
    hash.update(request.expected_frontier.to_be_bytes());
    hash.update(request.source.source_id.to_be_bytes());
    hash.update(request.source.sha256);
    hash.update((request.canonical_record.len() as u64).to_be_bytes());
    hash.update(&request.canonical_record);
    hash.finalize().into()
}

/// The adapter must pass its authenticated binding and current durable grant,
/// and execute lookup, this decision, and any commit in one serialized transaction.
/// Lookup is invoked only after the current grant permits receipt disclosure.
/// This function does not validate revision bytes, authenticate peers, or commit.
pub fn decide(
    peer: &Binding,
    grant: &Grant,
    request: &Request,
    frontier: u64,
    lookup: impl FnOnce(ReceiptKey<'_>) -> Result<Option<Prior>, Error>,
) -> Result<Decision, Error> {
    if !grant.active
        || !match request.kind {
            RecordKind::FrozenSnapshot => grant.freeze_snapshot,
            RecordKind::ReviewContribution => grant.write_review,
            RecordKind::ReviewSeal => grant.seal_review,
            RecordKind::ProposalAcceptance => grant.accept_review,
            RecordKind::Revision | RecordKind::Relation | RecordKind::Attestation => {
                grant.submit_corpus
            }
        }
        || !grant.disclose_receipts
        || peer != &grant.binding
        || request.receiver != peer.receiver
        || request.scope != peer.scope
        || request.restore_epoch != peer.restore_epoch
    {
        return Err(Error::Denied);
    }
    if !valid(&peer.receiver)
        || !valid(&peer.scope)
        || !valid(&peer.principal)
        || !valid(&request.command_id)
        || !valid(&request.source.origin)
        || !(1..=i64::MAX as u64).contains(&request.source.source_id)
        || request.canonical_record.is_empty()
        || request.canonical_record.len() > MAX_RECORD_BYTES
    {
        return Err(Error::Invalid);
    }
    let request_digest = digest(request, &peer.principal);
    let key = ReceiptKey {
        receiver: &peer.receiver,
        scope: &peer.scope,
        restore_epoch: peer.restore_epoch,
        principal: &peer.principal,
        command_id: &request.command_id,
    };
    if let Some(prior) = lookup(key)? {
        if !(1..=frontier).contains(&prior.ordinal) {
            return Err(Error::InconsistentReceipt);
        }
        if prior.request_digest != request_digest {
            return Err(Error::Conflict);
        }
        return Ok(Decision::Replay(prior));
    }
    if request.expected_frontier != frontier {
        return Err(Error::StaleFrontier);
    }
    let ordinal = frontier.checked_add(1).ok_or(Error::Overflow)?;
    Ok(Decision::Commit {
        request_digest,
        ordinal,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn binding() -> Binding {
        Binding {
            receiver: "receiver".into(),
            scope: "scope".into(),
            restore_epoch: 3,
            principal: "issuer".into(),
            credential_generation: 1,
        }
    }
    fn request() -> Request {
        Request {
            receiver: "receiver".into(),
            scope: "scope".into(),
            restore_epoch: 3,
            command_id: "cmd".into(),
            expected_frontier: 4,
            kind: RecordKind::Revision,
            canonical_record: vec![1, 2],
            source: RetainedSource {
                origin: "origin".into(),
                source_id: 9,
                sha256: [21; 32],
            },
        }
    }
    fn grant(b: &Binding) -> Grant {
        Grant {
            binding: b.clone(),
            active: true,
            submit_corpus: true,
            freeze_snapshot: false,
            write_review: false,
            seal_review: false,
            accept_review: false,
            disclose_receipts: true,
        }
    }
    #[test]
    fn freeze_and_corpus_permissions_are_independent_and_tags_are_distinct() {
        let peer = binding();
        let corpus = request();
        let mut freeze = corpus.clone();
        freeze.kind = RecordKind::FrozenSnapshot;
        let mut only_freeze = grant(&peer);
        only_freeze.submit_corpus = false;
        only_freeze.freeze_snapshot = true;
        assert_eq!(
            decide(&peer, &only_freeze, &corpus, 4, |_| panic!("denied lookup")),
            Err(Error::Denied)
        );
        assert!(matches!(
            decide(&peer, &only_freeze, &freeze, 4, |_| Ok(None)),
            Ok(Decision::Commit { .. })
        ));
        assert_eq!(
            decide(&peer, &grant(&peer), &freeze, 4, |_| panic!(
                "denied lookup"
            )),
            Err(Error::Denied)
        );
        assert_ne!(
            digest(&corpus, &peer.principal),
            digest(&freeze, &peer.principal)
        );
        assert_eq!(RecordKind::FrozenSnapshot.tag(), 5);
        assert_eq!(FrozenSnapshotBinding::decode(b"{}"), Err(Error::Invalid));
    }

    #[test]
    fn review_seal_and_acceptance_permissions_are_independent() {
        let peer = binding();
        for (kind, denied_kind) in [
            (RecordKind::ReviewSeal, RecordKind::ProposalAcceptance),
            (RecordKind::ProposalAcceptance, RecordKind::ReviewSeal),
        ] {
            let mut req = request();
            req.kind = kind;
            let mut g = grant(&peer);
            g.seal_review = kind == RecordKind::ReviewSeal;
            g.accept_review = kind == RecordKind::ProposalAcceptance;
            assert!(matches!(
                decide(&peer, &g, &req, 4, |_| Ok(None)),
                Ok(Decision::Commit { .. })
            ));

            req.kind = denied_kind;
            assert_eq!(
                decide(&peer, &g, &req, 4, |_| panic!("denied lookup")),
                Err(Error::Denied)
            );
        }
    }
    #[test]
    fn denial_precedes_lookup_for_all_binding_and_permission_failures() {
        let b = binding();
        let r = request();
        let mut cases = Vec::new();
        let mut g = grant(&b);
        g.active = false;
        cases.push(g);
        let mut g = grant(&b);
        g.submit_corpus = false;
        cases.push(g);
        let mut g = grant(&b);
        g.disclose_receipts = false;
        cases.push(g);
        let mut g = grant(&b);
        g.binding.credential_generation += 1;
        cases.push(g);
        let mut g = grant(&b);
        g.binding.restore_epoch += 1;
        cases.push(g);
        let mut g = grant(&b);
        g.binding.principal = "other".into();
        cases.push(g);
        for g in cases {
            assert_eq!(
                decide(&b, &g, &r, 4, |_| panic!("forbidden lookup")),
                Err(Error::Denied)
            );
        }
        let mut r = request();
        r.receiver = "other".into();
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_| panic!("forbidden lookup")),
            Err(Error::Denied)
        );
        let mut r = request();
        r.scope = "other".into();
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_| panic!("forbidden lookup")),
            Err(Error::Denied)
        );
        let mut r = request();
        r.restore_epoch += 1;
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_| panic!("forbidden lookup")),
            Err(Error::Denied)
        );
    }
    #[test]
    fn regrant_replays_before_cas_and_new_commands_are_fenced() {
        let b = binding();
        let r = request();
        let Decision::Commit {
            request_digest,
            ordinal,
        } = decide(&b, &grant(&b), &r, 4, |_| Ok(None)).unwrap()
        else {
            panic!("commit")
        };
        assert_eq!(ordinal, 5);
        let mut regranted = b.clone();
        regranted.credential_generation += 1;
        let prior = Prior {
            request_digest,
            ordinal,
        };
        assert_eq!(
            decide(&regranted, &grant(&regranted), &r, 9, |key| {
                assert_eq!(
                    (
                        key.receiver,
                        key.scope,
                        key.restore_epoch,
                        key.principal,
                        key.command_id
                    ),
                    ("receiver", "scope", 3, "issuer", "cmd")
                );
                Ok(Some(prior.clone()))
            }),
            Ok(Decision::Replay(prior.clone()))
        );
        let mut changed = r.clone();
        changed.canonical_record.push(3);
        assert_eq!(
            decide(&regranted, &grant(&regranted), &changed, 9, |_| Ok(Some(
                prior.clone()
            ))),
            Err(Error::Conflict)
        );
        assert_eq!(
            decide(&b, &grant(&b), &r, 9, |_| Ok(None)),
            Err(Error::StaleFrontier)
        );
        let mut other_kind = r.clone();
        other_kind.kind = RecordKind::Attestation;
        assert_eq!(
            decide(&b, &grant(&b), &other_kind, 9, |_| Ok(Some(prior.clone()))),
            Err(Error::Conflict)
        );
        let mut other_source = r.clone();
        other_source.source.sha256[0] ^= 1;
        assert_eq!(
            decide(&b, &grant(&b), &other_source, 9, |_| Ok(Some(
                prior.clone()
            ))),
            Err(Error::Conflict)
        );
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_| Err(Error::ReceiptUnavailable)),
            Err(Error::ReceiptUnavailable)
        );
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_| Ok(Some(prior))),
            Err(Error::InconsistentReceipt)
        );
        let mut overflow = r.clone();
        overflow.expected_frontier = u64::MAX;
        assert_eq!(
            decide(&b, &grant(&b), &overflow, u64::MAX, |_| Ok(None)),
            Err(Error::Overflow)
        );
    }
}
