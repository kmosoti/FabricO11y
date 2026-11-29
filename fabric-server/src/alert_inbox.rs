//! Opt-in, in-process journal owner and ephemeral authenticated page cursors.
use crate::alert_journal::{
    AlertJournal, InboxEntry, InboxPage, IntentState, JournalError, PagePosition,
};
use fabric::canonical::{
    self, AlertInboxCheckpoint, AlertInboxEntry, AlertLifecycle, AlertValidity, AlertWorkState,
    Response,
};
use fabric_alert::{Lifecycle, Sample, Validity};
use fabric_ops::{
    Shape,
    registry::{Descriptor, Operation, Registry},
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

/// One immutable principal-to-provision binding. Credentials must be private files.
#[derive(Clone, Debug)]
pub struct AlertReaderGrant {
    pub principal: String,
    pub provision_id: String,
    pub credential_file: std::path::PathBuf,
}
/// The caller retains the one journal owner and may share it with its in-process producer.
/// This does not provide multi-process access or independently anchored backup continuity.
pub struct AlertInboxConfig {
    pub provision_id: String,
    pub journal: Arc<Mutex<AlertJournal>>,
    pub grants: Vec<AlertReaderGrant>,
}
pub(crate) struct Runtime {
    pub provision_id: String,
    pub journal: Arc<Mutex<AlertJournal>>,
    key: [u8; 32],
    started: Instant,
    epoch: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u32,
    authority: String,
    principal: String,
    provision: String,
    epoch: String,
    through: u64,
    after: u64,
    expires: u64,
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Option<Vec<u8>> {
    let (pairs, remainder) = s.as_bytes().as_chunks::<2>();
    if !remainder.is_empty()
        || s.len() > 4096
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    pairs
        .iter()
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok())
        .collect()
}
fn mac(key: &[u8; 32], body: &[u8]) -> Hmac<Sha256> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key length");
    m.update(b"fabric-alert-inbox-cursor-v1\0");
    m.update(body);
    m
}
struct InboxOperation;
impl Operation for InboxOperation {
    type Request = (u32, u32, Option<String>);
    type Response = Result<Response, String>;
    const DESCRIPTOR: Descriptor = Descriptor {
        protocol: "fabric.canonical",
        protocol_version: 1,
        operation: "alert_inbox_page",
        operation_version: 1,
        shape: Shape::Unary,
    };
}
struct ResumeOperation;
impl Operation for ResumeOperation {
    type Request = (u32, u32, AlertInboxCheckpoint);
    type Response = Result<Response, String>;
    const DESCRIPTOR: Descriptor = Descriptor {
        protocol: "fabric.canonical",
        protocol_version: 1,
        operation: "alert_inbox_resume",
        operation_version: 1,
        shape: Shape::Unary,
    };
}
struct BoundPageOperation;
impl Operation for BoundPageOperation {
    type Request = u32;
    type Response = Result<Response, String>;
    const DESCRIPTOR: Descriptor = Descriptor {
        protocol: "fabric.canonical",
        protocol_version: 1,
        operation: "alert_inbox_page_bound",
        operation_version: 1,
        shape: Shape::Unary,
    };
}
struct BoundResumeOperation;
impl Operation for BoundResumeOperation {
    type Request = (u32, AlertInboxCheckpoint);
    type Response = Result<Response, String>;
    const DESCRIPTOR: Descriptor = Descriptor {
        protocol: "fabric.canonical",
        protocol_version: 1,
        operation: "alert_inbox_resume_bound",
        operation_version: 1,
        shape: Shape::Unary,
    };
}
const OPERATIONS: &[Descriptor] = &[
    InboxOperation::DESCRIPTOR,
    ResumeOperation::DESCRIPTOR,
    BoundPageOperation::DESCRIPTOR,
    BoundResumeOperation::DESCRIPTOR,
];
impl Runtime {
    pub fn new(config: AlertInboxConfig) -> Result<Self, String> {
        Ok(Self {
            provision_id: config.provision_id,
            journal: config.journal,
            key: crate::segment_ticket::new_key()?,
            started: Instant::now(),
            epoch: canonical::random_nonce_hex()?,
        })
    }
    pub fn page(
        &self,
        authority: &str,
        principal: &str,
        provision: &str,
        version: u32,
        limit: u32,
        cursor: Option<String>,
    ) -> Result<Response, String> {
        let operation = Registry::new(OPERATIONS)
            .map_err(|_| "alert operation registry")?
            .negotiate::<InboxOperation>("fabric.canonical", 1, "alert_inbox_page", version)
            .map_err(|_| "unsupported alert operation")?;
        operation.call((version, limit, cursor), |(version, limit, cursor)| {
            self.page_v1(authority, principal, provision, version, limit, cursor)
        })
    }
    fn page_v1(
        &self,
        authority: &str,
        principal: &str,
        provision: &str,
        version: u32,
        limit: u32,
        cursor: Option<String>,
    ) -> Result<Response, String> {
        if !(1..=4).contains(&limit) || provision != self.provision_id {
            return Err("invalid alert inbox request".into());
        }
        let position = if let Some(token) = cursor {
            if token.len() > 4096 {
                return Err("invalid alert cursor or resume required".into());
            }
            let (body, tag) = token
                .split_once('.')
                .ok_or("invalid alert cursor or resume required")?;
            let body = unhex(body).ok_or("invalid alert cursor or resume required")?;
            let tag = unhex(tag).ok_or("invalid alert cursor or resume required")?;
            mac(&self.key, &body)
                .verify_slice(&tag)
                .map_err(|_| "invalid alert cursor or resume required")?;
            let c: Cursor = serde_json::from_slice(&body)
                .map_err(|_| "invalid alert cursor or resume required")?;
            if c.version != version
                || c.authority != authority
                || c.principal != principal
                || c.provision != provision
                || c.epoch != self.epoch
                || c.expires <= self.started.elapsed().as_secs()
                || c.after >= c.through
            {
                return Err("invalid alert cursor or resume required".into());
            }
            Some(PagePosition {
                through: c.through,
                after: c.after,
            })
        } else {
            None
        };
        // Never queue unbounded work behind a producer or another page.
        let journal = self.journal.try_lock().map_err(|_| "alert inbox busy")?;
        let scope = &journal.provision().scope;
        let page = journal
            .read_inbox_page(authority, scope, position, limit)
            .map_err(|_| "alert inbox unavailable")?;
        self.response(authority, principal, provision, version, page)
    }
    /// Reauthorize before this call; validate the exact persisted receipt under the
    /// same owner lock that captures the new frontier and reads its first page.
    pub fn resume(
        &self,
        authority: &str,
        principal: &str,
        provision: &str,
        version: u32,
        limit: u32,
        checkpoint: AlertInboxCheckpoint,
    ) -> Result<Response, String> {
        let operation = Registry::new(OPERATIONS)
            .map_err(|_| "alert operation registry")?
            .negotiate::<ResumeOperation>("fabric.canonical", 1, "alert_inbox_resume", version)
            .map_err(|_| "unsupported alert operation")?;
        operation.call(
            (version, limit, checkpoint),
            |(version, limit, checkpoint)| {
                if !(1..=4).contains(&limit) || provision != self.provision_id {
                    return Err("invalid alert inbox request".into());
                }
                if checkpoint.ordinal == 0
                    || checkpoint.event_id.len() > 128
                    || checkpoint.event_id.is_empty()
                {
                    return Ok(Response::AlertInboxResumeGap);
                }
                let journal = self.journal.try_lock().map_err(|_| "alert inbox busy")?;
                let scope = &journal.provision().scope;
                let anchor = match journal.read_page(
                    authority,
                    scope,
                    Some(PagePosition {
                        through: checkpoint.ordinal,
                        after: checkpoint.ordinal - 1,
                    }),
                    1,
                ) {
                    Ok(page) => page,
                    Err(JournalError::Invalid) => return Ok(Response::AlertInboxResumeGap),
                    Err(_) => return Err("alert inbox unavailable".into()),
                };
                let entry = &anchor.entries[0];
                if entry.receipt.event_id != checkpoint.event_id
                    || entry.receipt_sha256 != checkpoint.receipt_sha256
                {
                    return Ok(Response::AlertInboxResumeGap);
                }
                let current = journal
                    .read_page(authority, scope, None, 1)
                    .map_err(|_| "alert inbox unavailable")?
                    .through;
                if current < checkpoint.ordinal {
                    return Ok(Response::AlertInboxResumeGap);
                }
                let page = if current == checkpoint.ordinal {
                    InboxPage {
                        through: current,
                        entries: Vec::new(),
                        next: None,
                    }
                } else {
                    journal
                        .read_inbox_page(
                            authority,
                            scope,
                            Some(PagePosition {
                                through: current,
                                after: checkpoint.ordinal,
                            }),
                            limit,
                        )
                        .map_err(|_| "alert inbox unavailable")?
                };
                self.response(authority, principal, provision, version, page)
            },
        )
    }
    /// A separate response shape preserves legacy page consumers while asserting
    /// the authenticated grant identity on every successful page.
    pub fn bound_page(
        &self,
        authority: &str,
        principal: &str,
        provision: &str,
        limit: u32,
        checkpoint: Option<AlertInboxCheckpoint>,
    ) -> Result<Response, String> {
        let registry = Registry::new(OPERATIONS).map_err(|_| "alert operation registry")?;
        let response = if let Some(checkpoint) = checkpoint {
            registry
                .negotiate::<BoundResumeOperation>(
                    "fabric.canonical",
                    1,
                    "alert_inbox_resume_bound",
                    1,
                )
                .map_err(|_| "unsupported alert operation")?
                .call((limit, checkpoint), |(limit, checkpoint)| {
                    self.resume(authority, principal, provision, 1, limit, checkpoint)
                })?
        } else {
            registry
                .negotiate::<BoundPageOperation>("fabric.canonical", 1, "alert_inbox_page_bound", 1)
                .map_err(|_| "unsupported alert operation")?
                .call(limit, |limit| {
                    self.page(authority, principal, provision, 1, limit, None)
                })?
        };
        match response {
            Response::AlertInboxResumeGap => Ok(Response::AlertInboxResumeGap),
            Response::AlertInboxPage {
                version: 1,
                through,
                entries,
                next_cursor,
            } => {
                let response = Response::AlertInboxPageBound {
                    version: 1,
                    authority: authority.into(),
                    principal: principal.into(),
                    provision: provision.into(),
                    through,
                    entries,
                    next_cursor,
                };
                if serde_json::to_vec(&response)
                    .map_err(|_| "alert inbox encoding")?
                    .len()
                    > 256 * 1024
                {
                    return Err("alert inbox response limit".into());
                }
                Ok(response)
            }
            _ => Err("alert inbox unavailable".into()),
        }
    }
    fn response(
        &self,
        authority: &str,
        principal: &str,
        provision: &str,
        version: u32,
        page: InboxPage,
    ) -> Result<Response, String> {
        let next_cursor = if let Some(p) = page.next {
            let c = Cursor {
                version,
                authority: authority.into(),
                principal: principal.into(),
                provision: provision.into(),
                epoch: self.epoch.clone(),
                through: p.through,
                after: p.after,
                expires: self
                    .started
                    .elapsed()
                    .as_secs()
                    .checked_add(300)
                    .ok_or("alert cursor clock")?,
            };
            let body = serde_json::to_vec(&c).map_err(|_| "alert cursor encoding")?;
            Some(format!(
                "{}.{}",
                hex(&body),
                hex(&mac(&self.key, &body).finalize().into_bytes())
            ))
        } else {
            None
        };
        let response = Response::AlertInboxPage {
            version,
            through: page.through,
            entries: page.entries.into_iter().map(alert_entry).collect(),
            next_cursor,
        };
        if serde_json::to_vec(&response)
            .map_err(|_| "alert inbox encoding")?
            .len()
            > 256 * 1024
        {
            return Err("alert inbox response limit".into());
        }
        Ok(response)
    }
}

fn alert_entry(entry: InboxEntry) -> AlertInboxEntry {
    let receipt = entry.event.receipt;
    let input = receipt.decision.input;
    AlertInboxEntry {
        event_id: receipt.event_id,
        intent_id: receipt.intent_id,
        ordinal: receipt.version,
        receipt_sha256: entry.event.receipt_sha256,
        source_frontier: input.frontier,
        evaluation_time: input.time,
        lifecycle: match receipt.decision.lifecycle {
            Lifecycle::Inactive => AlertLifecycle::Inactive,
            Lifecycle::Pending => AlertLifecycle::Pending,
            Lifecycle::Firing => AlertLifecycle::Firing,
            Lifecycle::Recovering => AlertLifecycle::Recovering,
            Lifecycle::Resolved => AlertLifecycle::Resolved,
        },
        validity: match receipt.decision.validity {
            Validity::Covered => AlertValidity::Covered,
            Validity::NoData => AlertValidity::NoData,
            Validity::Stale => AlertValidity::Stale,
            Validity::Partial => AlertValidity::Partial,
            Validity::Error => AlertValidity::Error,
            Validity::Unavailable => AlertValidity::Unavailable,
            Validity::Denied => AlertValidity::Denied,
        },
        evidence_reference: match input.sample {
            Sample::Covered { evidence, .. } => Some(evidence),
            Sample::Missing(_) => None,
        },
        work_state: entry.work_state.map(|state| match state {
            IntentState::LegacyUnmanaged => AlertWorkState::LegacyUnmanaged,
            IntentState::Queued => AlertWorkState::Queued,
            IntentState::Leased => AlertWorkState::Leased,
            IntentState::Uncertain => AlertWorkState::Uncertain,
        }),
    }
}
