//! Explicit owner-provisioned issuer profile; not enabled by default.
use std::path::PathBuf;
#[derive(Clone, Debug)]
pub struct IssuerProvision {
    pub restore_epoch: u64,
    pub policy_sha256: [u8; 32],
    pub physical_reserve_bytes: u64,
    pub aggregate_bytes: u64,
    pub scopes: Vec<IssuerScope>,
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
    pub disclose_receipts: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct ProvisionedPrincipal {
    pub binding: fabric_evidence::issuer::Binding,
    pub credential_sha256: [u8; 32],
    pub can_submit_corpus: bool,
    pub disclose_receipts: bool,
}
