//! Bounded canonical contribution bytes. Decoding establishes structure only,
//! not admission, authentication, custody, or approval.
use crate::{
    ActorId, Contribution, ContributionId, Kind, MAX_KIND_COMPONENT_BYTES, MAX_PARENTS,
    PrincipalId, TeamId,
};
use std::collections::BTreeSet;

const MAGIC: &[u8] = b"fabric-colloquium/contribution\0\x01";
const MAX_BYTES: usize =
    MAGIC.len() + 32 * (4 + MAX_PARENTS) + 1 + 1 + 2 * (2 + MAX_KIND_COMPONENT_BYTES) + 2;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    Invalid,
    Limit,
}

fn component(out: &mut Vec<u8>, value: &str) -> Result<(), CodecError> {
    if value.is_empty() || value.len() > MAX_KIND_COMPONENT_BYTES {
        return Err(CodecError::Invalid);
    }
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}
/// Canonical profile v1; identifiers remain caller claims.
pub fn encode_contribution(value: &Contribution) -> Result<Vec<u8>, CodecError> {
    if value.parents.len() > MAX_PARENTS {
        return Err(CodecError::Limit);
    }
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&value.id.0);
    out.extend_from_slice(&value.actor.0);
    out.extend_from_slice(&value.principal.0);
    match value.team {
        None => out.push(0),
        Some(team) => {
            out.push(1);
            out.extend_from_slice(&team.0);
        }
    }
    match &value.kind {
        Kind::Discussion => out.push(0),
        Kind::Proposal => out.push(1),
        Kind::Custom { namespace, name } => {
            out.push(2);
            component(&mut out, namespace)?;
            component(&mut out, name)?;
        }
    }
    out.extend_from_slice(&(value.parents.len() as u16).to_be_bytes());
    for parent in &value.parents {
        out.extend_from_slice(&parent.0);
    }
    Ok(out)
}
struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], CodecError> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(CodecError::Invalid)?;
        let value = self
            .bytes
            .get(self.position..end)
            .ok_or(CodecError::Invalid)?;
        self.position = end;
        Ok(value)
    }
    fn byte(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    fn count(&mut self) -> Result<usize, CodecError> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().map_err(|_| CodecError::Invalid)?) as usize)
    }
    fn id(&mut self) -> Result<[u8; 32], CodecError> {
        self.take(32)?.try_into().map_err(|_| CodecError::Invalid)
    }
    fn component(&mut self) -> Result<String, CodecError> {
        let len = self.count()?;
        if len == 0 || len > MAX_KIND_COMPONENT_BYTES {
            return Err(CodecError::Invalid);
        }
        Ok(std::str::from_utf8(self.take(len)?)
            .map_err(|_| CodecError::Invalid)?
            .to_owned())
    }
}
/// Reject noncanonical order, duplicate parents, malformed values and trailing bytes.
pub fn decode_contribution(bytes: &[u8]) -> Result<Contribution, CodecError> {
    if bytes.len() > MAX_BYTES {
        return Err(CodecError::Limit);
    }
    let mut r = Reader { bytes, position: 0 };
    if r.take(MAGIC.len())? != MAGIC {
        return Err(CodecError::Invalid);
    }
    let id = ContributionId(r.id()?);
    let actor = ActorId(r.id()?);
    let principal = PrincipalId(r.id()?);
    let team = match r.byte()? {
        0 => None,
        1 => Some(TeamId(r.id()?)),
        _ => return Err(CodecError::Invalid),
    };
    let kind = match r.byte()? {
        0 => Kind::Discussion,
        1 => Kind::Proposal,
        2 => Kind::Custom {
            namespace: r.component()?,
            name: r.component()?,
        },
        _ => return Err(CodecError::Invalid),
    };
    let count = r.count()?;
    if count > MAX_PARENTS {
        return Err(CodecError::Limit);
    }
    let mut parents = BTreeSet::new();
    let mut previous = None;
    for _ in 0..count {
        let parent = ContributionId(r.id()?);
        if previous.is_some_and(|last| last >= parent) {
            return Err(CodecError::Invalid);
        }
        previous = Some(parent);
        parents.insert(parent);
    }
    let value = Contribution {
        id,
        actor,
        principal,
        team,
        kind,
        parents,
    };
    if r.position != bytes.len() || encode_contribution(&value)? != bytes {
        return Err(CodecError::Invalid);
    }
    Ok(value)
}
