//! Canonical claims for the review issuer. The receiver resolves every
//! reference against issued records before admitting any of these claims.

use crate::issuer::{Error, MAX_RECORD_BYTES, Receipt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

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
