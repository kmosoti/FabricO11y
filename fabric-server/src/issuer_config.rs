//! Explicit owner-provisioned issuer profile; not enabled by default.
use std::path::PathBuf;
#[derive(Clone, Debug)]
pub struct IssuerProvision {
    pub restore_epoch: u64,
    pub policy_sha256: [u8; 32],
    pub physical_reserve_bytes: u64,
    pub aggregate_bytes: u64,
    pub scopes: Vec<IssuerScope>,
    /// Append-only immutable roster versions; omission does not revoke earlier versions.
    pub rosters: Vec<IssuerRoster>,
}
#[derive(Clone, Debug)]
pub struct IssuerScope {
    pub name: String,
    pub allowed_origin: String,
    pub max_bytes: u64,
    pub max_rows: u32,
    pub principals: Vec<IssuerPrincipal>,
}
#[derive(Clone, Debug)]
pub struct IssuerPrincipal {
    pub name: String,
    pub credential_generation: u64,
    pub credential_file: PathBuf,
    pub can_submit_corpus: bool,
    pub can_freeze_snapshot: bool,
    pub can_seal_review: bool,
    pub can_accept_review: bool,
    pub review_author: Option<IssuerReviewAuthor>,
    pub disclose_receipts: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct ProvisionedPrincipal {
    pub binding: fabric_evidence::issuer::Binding,
    pub credential_sha256: [u8; 32],
    pub can_submit_corpus: bool,
    pub can_freeze_snapshot: bool,
    pub can_seal_review: bool,
    pub can_accept_review: bool,
    pub review_author: Option<IssuerReviewAuthor>,
    pub disclose_receipts: bool,
}

/// Ordered membership supplied through explicit owner provisioning.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssuerRoster {
    pub scope: String,
    pub origin: String,
    pub producer: String,
    pub cluster_id: String,
    pub version: u64,
    pub cases: Vec<String>,
    pub definition: fabric_evidence::durable_snapshot::Definition,
}

/// Stable actor and team attribution assigned by the scope owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IssuerReviewAuthor {
    pub actor: [u8; 32],
    pub team: [u8; 32],
}
