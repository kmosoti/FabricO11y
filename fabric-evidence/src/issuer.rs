//! Unratified pure corpus-revision commit decision. All authentication,
//! durable grant reads, receipt lookup, and atomic commit belong to the adapter.
use sha2::{Digest, Sha256};

const MAX_ID: usize = 128;
const MAX_REQUEST: usize = 65_536;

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
    pub corpus_revision: bool,
    pub disclose_receipts: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub receiver: String,
    pub scope: String,
    pub restore_epoch: u64,
    pub command_id: String,
    pub expected_frontier: u64,
    pub revision_bytes: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prior {
    pub request_digest: [u8; 32],
    pub ordinal: u64,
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
        principal,
    ] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    hash.update(request.restore_epoch.to_be_bytes());
    hash.update(request.expected_frontier.to_be_bytes());
    hash.update((request.revision_bytes.len() as u64).to_be_bytes());
    hash.update(&request.revision_bytes);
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
    lookup: impl FnOnce(&str, &str, &str) -> Option<Prior>,
) -> Result<Decision, Error> {
    if !grant.active
        || !grant.corpus_revision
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
        || request.revision_bytes.is_empty()
        || request.revision_bytes.len() > MAX_REQUEST
    {
        return Err(Error::Invalid);
    }
    let request_digest = digest(request, &peer.principal);
    if let Some(prior) = lookup(&peer.scope, &peer.principal, &request.command_id) {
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
            revision_bytes: vec![1, 2],
        }
    }
    fn grant(b: &Binding) -> Grant {
        Grant {
            binding: b.clone(),
            active: true,
            corpus_revision: true,
            disclose_receipts: true,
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
        g.corpus_revision = false;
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
                decide(&b, &g, &r, 4, |_, _, _| panic!("forbidden lookup")),
                Err(Error::Denied)
            );
        }
        let mut r = request();
        r.receiver = "other".into();
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_, _, _| panic!("forbidden lookup")),
            Err(Error::Denied)
        );
        let mut r = request();
        r.scope = "other".into();
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_, _, _| panic!("forbidden lookup")),
            Err(Error::Denied)
        );
        let mut r = request();
        r.restore_epoch += 1;
        assert_eq!(
            decide(&b, &grant(&b), &r, 4, |_, _, _| panic!("forbidden lookup")),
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
        } = decide(&b, &grant(&b), &r, 4, |_, _, _| None).unwrap()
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
            decide(
                &regranted,
                &grant(&regranted),
                &r,
                9,
                |scope, principal, id| {
                    assert_eq!((scope, principal, id), ("scope", "issuer", "cmd"));
                    Some(prior.clone())
                }
            ),
            Ok(Decision::Replay(prior.clone()))
        );
        let mut changed = r.clone();
        changed.revision_bytes.push(3);
        assert_eq!(
            decide(&regranted, &grant(&regranted), &changed, 9, |_, _, _| Some(
                prior
            )),
            Err(Error::Conflict)
        );
        assert_eq!(
            decide(&b, &grant(&b), &r, 9, |_, _, _| None),
            Err(Error::StaleFrontier)
        );
        let mut overflow = r.clone();
        overflow.expected_frontier = u64::MAX;
        assert_eq!(
            decide(&b, &grant(&b), &overflow, u64::MAX, |_, _, _| None),
            Err(Error::Overflow)
        );
    }
}
