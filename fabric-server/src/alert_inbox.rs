//! Opt-in, in-process journal owner and ephemeral authenticated page cursors.
use crate::alert_journal::{AlertJournal, PagePosition};
use fabric::canonical::{self, Response};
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
/// This does not provide multi-process access or durable continuation across restart.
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
    instance: String,
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0
        || s.len() > 4096
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    s.as_bytes()
        .chunks_exact(2)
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
const OPERATIONS: &[Descriptor] = &[InboxOperation::DESCRIPTOR];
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
                instance: canonical::random_nonce_hex()?,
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
        let entries = page
            .entries
            .into_iter()
            .map(|entry| serde_json::to_value(entry).map_err(|_| "alert inbox encoding"))
            .collect::<Result<Vec<_>, _>>()?;
        let response = Response::AlertInboxPage {
            version,
            through: page.through,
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
}
