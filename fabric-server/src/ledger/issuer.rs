//! Issuer state is owned by the canonical SQLite receiver. Only the authenticated
//! request adapter may supply a binding. The ledger always rechecks the grant.

mod review;
mod snapshot;

use super::{Ledger, RESERVE, err};
use crate::issuer_config::{IssuerProvision, IssuerRoster, ProvisionedPrincipal};
use fabric::observation;
use fabric_corpus::{RevisionBody, SourceClaim};
use fabric_evidence::issuer::{
    self, Binding, Decision, Grant, Prior, Receipt, RecordKind, Request,
};
use rusqlite::{DropBehavior, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::fd::AsFd;
use std::path::Path;

#[cfg(test)]
static ISSUER_SQLITE_FULL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(not(test))]
use super::err as issuer_write_error;

#[cfg(test)]
fn issuer_write_error(error: rusqlite::Error) -> String {
    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        ISSUER_SQLITE_FULL.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    err(error)
}

#[cfg(test)]
pub(crate) fn issuer_sqlite_full_count() -> usize {
    ISSUER_SQLITE_FULL.load(std::sync::atomic::Ordering::SeqCst)
}

const MAX_PARENTS: usize = 64;
const MAX_PERSISTED_PRINCIPALS: u64 = 128;
const MAX_PERSISTED_SCOPES: u64 = 16;
const MAX_JOURNAL_SECTOR: u64 = 65536;

const ROSTER_KIND: u8 = 4;
const ROSTER_PRINCIPAL: &str = "@owner-provision";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS issuer_activation (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    schema_version INTEGER NOT NULL CHECK (schema_version=6),
    epoch INTEGER NOT NULL CHECK (epoch>0),
    policy BLOB NOT NULL CHECK (length(policy)=32),
    reserve_bytes INTEGER NOT NULL CHECK (reserve_bytes>0),
    byte_limit INTEGER NOT NULL CHECK (byte_limit>0)
) STRICT;
CREATE TABLE IF NOT EXISTS issuer_scope (
    epoch INTEGER NOT NULL,
    name TEXT NOT NULL,
    origin TEXT NOT NULL,
    row_limit INTEGER NOT NULL CHECK (row_limit>0),
    byte_limit INTEGER NOT NULL CHECK (byte_limit>0),
    frontier INTEGER NOT NULL DEFAULT 0 CHECK (frontier>=0),
    used_bytes INTEGER NOT NULL DEFAULT 0 CHECK (used_bytes>=0),
    roster_count INTEGER NOT NULL DEFAULT 0 CHECK (roster_count BETWEEN 0 AND 32),
    PRIMARY KEY(epoch, name)
) STRICT;
CREATE TABLE IF NOT EXISTS issuer_reserve_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    device BLOB NOT NULL CHECK (length(device)=8),
    inode BLOB NOT NULL CHECK (length(inode)=8),
    file_bytes BLOB NOT NULL CHECK (length(file_bytes)=8),
    capacity_bytes BLOB NOT NULL CHECK (length(capacity_bytes)=8),
    generation BLOB NOT NULL CHECK (length(generation)=16)
) STRICT;
CREATE TABLE IF NOT EXISTS issuer_principal (
    epoch INTEGER NOT NULL,
    principal TEXT NOT NULL,
    scope TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK (generation>0),
    credential_sha256 BLOB NOT NULL CHECK (length(credential_sha256)=32),
    active INTEGER NOT NULL CHECK (active IN (0,1)),
    can_submit INTEGER NOT NULL CHECK (can_submit IN (0,1)),
    can_freeze INTEGER NOT NULL CHECK (can_freeze IN (0,1)),
    can_seal_review INTEGER NOT NULL CHECK (can_seal_review IN (0,1)),
    can_accept_review INTEGER NOT NULL CHECK (can_accept_review IN (0,1)),
    can_disclose INTEGER NOT NULL CHECK (can_disclose IN (0,1)),
    review_actor BLOB CHECK (review_actor IS NULL OR length(review_actor)=32),
    review_team BLOB CHECK (review_team IS NULL OR length(review_team)=32),
    CHECK ((review_actor IS NULL)=(review_team IS NULL)),
    PRIMARY KEY(epoch, principal)
) STRICT;
CREATE TABLE IF NOT EXISTS issuer_record (
    epoch INTEGER NOT NULL,
    scope TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal>0),
    kind INTEGER NOT NULL CHECK (kind IN (1,2,3,4,5,6,7,8)),
    principal TEXT NOT NULL,
    command_id TEXT NOT NULL,
    request_sha256 BLOB NOT NULL CHECK (length(request_sha256)=32),
    record_sha256 BLOB NOT NULL CHECK (length(record_sha256)=32),
    object_id TEXT CHECK ((kind IN (1,4,5,6,7,8)) = (object_id IS NOT NULL)),
    body BLOB NOT NULL,
    receipt TEXT NOT NULL,
    PRIMARY KEY(epoch, scope, ordinal),
    UNIQUE(epoch, scope, principal, command_id),
    CHECK ((kind=4) = (principal='@owner-provision'))
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS issuer_record_revisions_and_relations
ON issuer_record(epoch,scope,kind,record_sha256) WHERE kind IN (1,2);
CREATE UNIQUE INDEX IF NOT EXISTS issuer_record_roster_versions
ON issuer_record(epoch,scope,object_id) WHERE kind=4;
CREATE UNIQUE INDEX IF NOT EXISTS issuer_record_snapshot_reports
ON issuer_record(epoch,scope,object_id) WHERE kind=5;
CREATE UNIQUE INDEX IF NOT EXISTS issuer_record_review_contributions
ON issuer_record(epoch,scope,object_id) WHERE kind=6;
CREATE INDEX IF NOT EXISTS issuer_record_review_decisions
ON issuer_record(epoch,scope,kind,object_id,ordinal) WHERE kind IN (6,7,8);";

#[derive(PartialEq, Eq)]
struct Activation {
    epoch: u64,
    policy: Vec<u8>,
    reserve: u64,
    aggregate: u64,
}
fn prepare_issuer_schema(tx: &Transaction<'_>) -> Result<(), String> {
    let existing: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name IN
         ('issuer_activation','issuer_scope','issuer_principal','issuer_record','issuer_roster','issuer_reserve_identity'))",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;
    if existing {
        let version: Option<u32> = tx
            .query_row(
                "SELECT schema_version FROM issuer_activation WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| "issuer schema requires reviewed migration")?;
        if version != Some(6) {
            return Err("issuer schema requires reviewed migration".into());
        }
        return Ok(());
    }
    tx.execute_batch(SCHEMA).map_err(err)
}
fn activation(tx: &Transaction<'_>) -> Result<Option<Activation>, String> {
    tx.query_row(
        "SELECT epoch,CASE WHEN typeof(policy)='blob' AND octet_length(policy)=32 THEN policy END,
         reserve_bytes,byte_limit FROM issuer_activation WHERE singleton=1",
        [],
        |row| {
            Ok(Activation {
                epoch: row.get(0)?,
                policy: row.get(1)?,
                reserve: row.get(2)?,
                aggregate: row.get(3)?,
            })
        },
    )
    .optional()
    .map_err(err)
}

fn reserve_identity(tx: &Transaction<'_>) -> Result<super::issuer_reserve::Identity, String> {
    let Some(active) = activation(tx)? else {
        return Err("issuer raw reserve unavailable; new commits refused".into());
    };
    let row = tx
        .query_row(
            "SELECT device,inode,file_bytes,capacity_bytes,generation FROM issuer_reserve_identity
         WHERE singleton=1 AND typeof(device)='blob' AND octet_length(device)=8
         AND typeof(inode)='blob' AND octet_length(inode)=8
         AND typeof(file_bytes)='blob' AND octet_length(file_bytes)=8
         AND typeof(capacity_bytes)='blob' AND octet_length(capacity_bytes)=8
         AND typeof(generation)='blob' AND octet_length(generation)=16",
            [],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                    r.get::<_, Vec<u8>>(4)?,
                ))
            },
        )
        .optional()
        .map_err(|_| "issuer raw reserve unavailable; new commits refused".to_owned())?;
    let Some((device, inode, file_bytes, capacity_bytes, generation)) = row else {
        return Err("issuer raw reserve unavailable; new commits refused".into());
    };
    let (Ok(device), Ok(inode), Ok(file_bytes), Ok(capacity_bytes), Ok(generation)) = (
        <[u8; 8]>::try_from(device),
        <[u8; 8]>::try_from(inode),
        <[u8; 8]>::try_from(file_bytes),
        <[u8; 8]>::try_from(capacity_bytes),
        <[u8; 16]>::try_from(generation),
    ) else {
        return Err("issuer raw reserve unavailable; new commits refused".into());
    };
    let identity = super::issuer_reserve::Identity {
        device: u64::from_le_bytes(device),
        inode: u64::from_le_bytes(inode),
        file_bytes: u64::from_le_bytes(file_bytes),
        capacity_bytes: u64::from_le_bytes(capacity_bytes),
        generation,
    };
    if identity.capacity_bytes != active.reserve {
        return Err("issuer raw reserve unavailable; new commits refused".into());
    }
    Ok(identity)
}

fn open_reserve_database(directory: &std::os::fd::OwnedFd) -> Result<std::fs::File, String> {
    rustix::fs::openat(
        directory,
        "canonical.sqlite",
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(|_| "issuer raw reserve unavailable; new commits refused".to_owned())
}

fn verify_reserve(
    tx: &Transaction<'_>,
    directory: &std::os::fd::OwnedFd,
) -> Result<std::fs::File, String> {
    let identity = reserve_identity(tx)?;
    let database = open_reserve_database(directory)?;
    super::issuer_reserve::verify(directory.as_fd(), database.as_fd(), &identity)
        .map_err(|_| "issuer raw reserve unavailable; new commits refused".to_owned())
}

/// A fully staged new raw batch may take the one-shot physical reserve before
/// COMMIT. Prefix retries and rejected staging never reach this point.
/// The owner's lock serializes this with issuance. Other filesystem writers
/// can still race the observed free space; SQLite remains the custody verdict.
pub(super) fn ensure_raw_commit_headroom(
    tx: &Transaction<'_>,
    directory: &std::os::fd::OwnedFd,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;

    const REFUSAL: &str = "canonical raw commit lacks physical headroom";
    let database = open_reserve_database(directory).map_err(|_| REFUSAL)?;
    let metadata = database.metadata().map_err(|_| REFUSAL)?;
    let page_count: u64 = tx
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(|_| REFUSAL)?;
    let page_size: u64 = tx
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(|_| REFUSAL)?;
    let allocated_length = metadata.len().min(metadata.blocks().saturating_mul(512));
    let growth = page_count
        .saturating_mul(page_size)
        .saturating_sub(allocated_length);
    // Include a separate floor for final journal metadata and recovery. This
    // floor is an admission observation, not a filesystem allocation grant.
    let required = growth.saturating_add(RESERVE).saturating_add(page_size);
    let available = super::issuer_reserve::free_bytes(directory.as_fd()).map_err(|_| REFUSAL)?;
    if available >= required {
        return Ok(());
    }
    let identity = reserve_identity(tx).map_err(|_| REFUSAL)?;
    super::issuer_reserve::release_for_raw(
        directory.as_fd(),
        database.as_fd(),
        &identity,
        required - available,
        required,
    )
    .map_err(|_| REFUSAL)?;
    Ok(())
}

fn provision_physical_reserve(
    owner_dir: &std::os::fd::OwnedFd,
    tx: &Transaction<'_>,
    bytes: u64,
    allow_allocate: bool,
) -> Result<(), String> {
    if !allow_allocate {
        return Ok(());
    }
    let identity_row: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM issuer_reserve_identity WHERE singleton=1)",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    if identity_row {
        return Err(
            "issuer raw reserve identity exists without activation; explicit migration required"
                .into(),
        );
    }
    let mut generation = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut generation))
        .map_err(err)?;
    let database = std::fs::File::from(
        rustix::fs::openat(
            owner_dir,
            "canonical.sqlite",
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC
                | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .map_err(err)?,
    );
    let identity = super::issuer_reserve::allocate(
        owner_dir.as_fd(),
        database.as_fd(),
        bytes,
        generation,
        RESERVE,
    )
    .map_err(err)?;
    tx.execute(
        "INSERT INTO issuer_reserve_identity VALUES(1,?1,?2,?3,?4,?5)",
        params![
            identity.device.to_le_bytes().as_slice(),
            identity.inode.to_le_bytes().as_slice(),
            identity.file_bytes.to_le_bytes().as_slice(),
            identity.capacity_bytes.to_le_bytes().as_slice(),
            identity.generation.as_slice()
        ],
    )
    .map_err(err)?;
    Ok(())
}

/// Count the staged database and conservatively charge a rollback journal
/// containing every database page. Charge at most one maximum-size SQLite
/// journal-sector header and the page number/checksum for each database page.
/// The existing PERSIST journal or non-database files can occupy more space.
fn has_reserved_room(
    tx: &Transaction<'_>,
    directory: &Path,
    quota: u64,
    reserve: u64,
) -> Result<(), String> {
    let page_count: u64 = tx
        .pragma_query_value(None, "page_count", |r| r.get(0))
        .map_err(err)?;
    let page_size: u64 = tx
        .pragma_query_value(None, "page_size", |r| r.get(0))
        .map_err(err)?;
    let mut database = page_count.saturating_mul(page_size);
    let mut journal = page_count
        .saturating_mul(page_size.saturating_add(MAX_JOURNAL_SECTOR + 8))
        .saturating_add(MAX_JOURNAL_SECTOR);
    let mut other = 0u64;
    for entry in fs::read_dir(directory).map_err(err)? {
        let entry = entry.map_err(err)?;
        let meta = entry.metadata().map_err(err)?;
        if !meta.is_file() {
            return Err("unexpected canonical state entry".into());
        }
        match entry.file_name().to_str() {
            Some("canonical.sqlite") => database = database.max(meta.len()),
            Some("canonical.sqlite-journal") => journal = journal.max(meta.len()),
            _ => other = other.saturating_add(meta.len()),
        }
    }
    if database
        .saturating_add(journal)
        .saturating_add(other)
        .saturating_add(reserve)
        > quota
    {
        return Err("issuer refused to consume canonical storage reserve".into());
    }
    Ok(())
}

fn roster_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}
/// The receipt and exact typed membership share one canonical scope ordinal.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RosterReceipt {
    pub receiver: String,
    pub restore_epoch: u64,
    pub scope: String,
    pub cluster_id: String,
    pub version: u64,
    pub ordinal: u64,
    pub policy_sha256: [u8; 32],
    pub roster_sha256: [u8; 32],
}

fn roster_command(key: &str) -> String {
    format!("owner:roster:{}", super::digest(key.as_bytes()))
}

fn roster_command_digest(body: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"fabric-owner-roster-provision-v2\0");
    digest.update(body);
    digest.finalize().into()
}

/// The caller owns the transaction and has already checked scope permission.
fn read_issuer_roster(
    tx: &Transaction<'_>,
    authority: &str,
    active: &Activation,
    scope: &str,
    cluster: &str,
    version: u64,
) -> Result<Option<(IssuerRoster, RosterReceipt)>, String> {
    if !roster_id(scope) || !roster_id(cluster) || version == 0 || version > i64::MAX as u64 {
        return Err("invalid roster key".into());
    }
    let key = format!("{cluster}:{version}");
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM issuer_record WHERE epoch=?1 AND scope=?2 AND kind=4 AND object_id=?3)",
        params![active.epoch,scope,key], |row| row.get(0),
    ).map_err(err)?;
    if !exists {
        return Ok(None);
    }
    let row = tx
        .query_row(
            "SELECT r.body,r.receipt,r.ordinal,r.request_sha256,r.record_sha256,s.origin
         FROM issuer_record r JOIN issuer_scope s ON s.epoch=r.epoch AND s.name=r.scope
         WHERE r.epoch=?1 AND r.scope=?2 AND r.kind=4 AND r.object_id=?3
         AND r.ordinal<=s.frontier AND r.principal=?4 AND r.command_id=?5
         AND typeof(r.body)='blob' AND octet_length(r.body) BETWEEN 1 AND 4096
         AND typeof(r.receipt)='text' AND octet_length(r.receipt) BETWEEN 1 AND 4096
         AND typeof(r.request_sha256)='blob' AND octet_length(r.request_sha256)=32
         AND typeof(r.record_sha256)='blob' AND octet_length(r.record_sha256)=32
         AND typeof(s.origin)='text' AND octet_length(s.origin) BETWEEN 1 AND 128",
            params![
                active.epoch,
                scope,
                key,
                ROSTER_PRINCIPAL,
                roster_command(&key)
            ],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()
        .map_err(err)?
        .ok_or("corrupt issuer roster")?;
    let (body, saved, ordinal, command_sha, record_sha, origin) = row;
    let roster: IssuerRoster =
        serde_json::from_slice(&body).map_err(|_| "corrupt issuer roster")?;
    validate_roster(&roster)?;
    let receipt: RosterReceipt =
        serde_json::from_str(&saved).map_err(|_| "corrupt roster receipt")?;
    let digest: [u8; 32] = Sha256::digest(&body).into();
    if roster.scope != scope
        || roster.origin != origin
        || roster.cluster_id != cluster
        || roster.version != version
        || serde_json::to_vec(&roster).map_err(err)? != body
        || receipt.receiver != authority
        || receipt.restore_epoch != active.epoch
        || receipt.scope != scope
        || receipt.cluster_id != cluster
        || receipt.version != version
        || receipt.ordinal != ordinal
        || receipt.policy_sha256.as_slice() != active.policy.as_slice()
        || receipt.roster_sha256 != digest
        || record_sha != digest
        || command_sha != roster_command_digest(&body)
        || serde_json::to_string(&receipt).map_err(err)? != saved
    {
        return Err("corrupt issuer roster".into());
    }
    Ok(Some((roster, receipt)))
}
fn validate_roster(roster: &IssuerRoster) -> Result<(), String> {
    roster
        .definition
        .validate()
        .map_err(|_| "invalid roster measurement definition")?;
    fabric_evidence::ReportScope::new(roster.origin.clone(), roster.producer.clone())
        .map_err(|_| "invalid roster report scope")?;
    if !roster_id(&roster.scope)
        || !roster_id(&roster.cluster_id)
        || roster.version == 0
        || roster.version > i64::MAX as u64
        || roster.cases.is_empty()
        || roster.cases.len() > fabric_evidence::durable_snapshot::MAX_DURABLE_CASES
        || roster.cases.iter().any(|s| !roster_id(s))
        || roster.cases.windows(2).any(|w| w[0] >= w[1])
    {
        return Err("invalid issuer roster".into());
    }
    Ok(())
}

fn audit_rosters(tx: &Transaction<'_>, authority: &str, active: &Activation) -> Result<(), String> {
    let mut records = tx
        .prepare(
            "SELECT CASE WHEN typeof(scope)='text' AND octet_length(scope) BETWEEN 1 AND 128 THEN scope END,
         CASE WHEN typeof(object_id)='text' AND octet_length(object_id) BETWEEN 3 AND 149 THEN object_id END
         FROM issuer_record WHERE epoch=?1 AND kind=4 LIMIT 257",
        )
        .map_err(err)?;
    let keys = records
        .query_map([active.epoch], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    let total: u64 = tx
        .query_row(
            "SELECT coalesce(sum(roster_count),0) FROM issuer_scope WHERE epoch=?1",
            [active.epoch],
            |row| row.get(0),
        )
        .map_err(err)?;
    let actual: u64 = tx
        .query_row(
            "SELECT count(*) FROM issuer_record WHERE kind=4",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;
    let scope_count_mismatch: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM issuer_scope s WHERE s.epoch=?1 AND s.roster_count !=
         (SELECT count(*) FROM issuer_record r WHERE r.epoch=s.epoch AND r.scope=s.name AND r.kind=4))",
        [active.epoch],
        |row| row.get(0),
    ).map_err(err)?;
    if total > 256 || actual != total || keys.len() as u64 != total || scope_count_mismatch {
        return Err("corrupt issuer roster inventory".into());
    }
    for (scope, key) in keys {
        let (cluster, version) = key.rsplit_once(':').ok_or("corrupt issuer roster key")?;
        let version = version
            .parse::<u64>()
            .map_err(|_| "corrupt issuer roster key")?;
        read_issuer_roster(tx, authority, active, &scope, cluster, version)?
            .ok_or("corrupt issuer roster key")?;
    }
    Ok(())
}

fn provision_roster(
    tx: &Transaction<'_>,
    authority: &str,
    active: &Activation,
    roster: &IssuerRoster,
) -> Result<(), String> {
    if let Some((existing, _)) = read_issuer_roster(
        tx,
        authority,
        active,
        &roster.scope,
        &roster.cluster_id,
        roster.version,
    )? {
        if existing != *roster {
            return Err("issuer roster version changed".into());
        }
        return Ok(());
    }
    let (frontier, rows, used, limit, count): (u64, u64, u64, u64, u64) = tx.query_row(
        "SELECT frontier,row_limit,used_bytes,byte_limit,roster_count FROM issuer_scope WHERE epoch=?1 AND name=?2",
        params![active.epoch,roster.scope],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
    ).map_err(err)?;
    let (total, all_rosters): (u64,u64) = tx.query_row(
        "SELECT coalesce(sum(used_bytes),0),coalesce(sum(roster_count),0) FROM issuer_scope WHERE epoch=?1",
        [active.epoch], |row| Ok((row.get(0)?,row.get(1)?)),
    ).map_err(err)?;
    if count >= 32 || all_rosters >= 256 {
        return Err("issuer roster retention limit".into());
    }
    let ordinal = frontier
        .checked_add(1)
        .filter(|next| *next <= rows)
        .ok_or("issuer scope row capacity exhausted")?;
    let body = serde_json::to_vec(roster).map_err(err)?;
    let receipt = RosterReceipt {
        receiver: authority.into(),
        restore_epoch: active.epoch,
        scope: roster.scope.clone(),
        cluster_id: roster.cluster_id.clone(),
        version: roster.version,
        ordinal,
        policy_sha256: active
            .policy
            .as_slice()
            .try_into()
            .map_err(|_| "corrupt issuer policy")?,
        roster_sha256: Sha256::digest(&body).into(),
    };
    let saved = serde_json::to_string(&receipt).map_err(err)?;
    let charge = (body.len() + saved.len()) as u64;
    if charge > limit.saturating_sub(used) || charge > active.aggregate.saturating_sub(total) {
        return Err("issuer roster capacity exhausted".into());
    }
    let key = format!("{}:{}", roster.cluster_id, roster.version);
    tx.execute(
        "INSERT INTO issuer_record VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            active.epoch,
            roster.scope,
            ordinal,
            ROSTER_KIND,
            ROSTER_PRINCIPAL,
            roster_command(&key),
            roster_command_digest(&body).as_slice(),
            receipt.roster_sha256.as_slice(),
            key,
            body,
            saved
        ],
    )
    .map_err(err)?;
    let updated = tx.execute(
        "UPDATE issuer_scope SET frontier=?1,used_bytes=used_bytes+?2,roster_count=roster_count+1
         WHERE epoch=?3 AND name=?4 AND frontier=?5",
        params![ordinal,charge,active.epoch,roster.scope,frontier],
    ).map_err(err)?;
    if updated != 1 {
        return Err("stale issuer roster frontier".into());
    }
    Ok(())
}

impl Ledger {
    #[cfg(test)]
    pub(crate) fn test_read_issuer_roster(
        &mut self,
        epoch: u64,
        scope: &str,
        cluster: &str,
        version: u64,
    ) -> Result<Option<(IssuerRoster, RosterReceipt)>, String> {
        let tx = self.conn.transaction().map_err(err)?;
        let active = activation(&tx)?
            .filter(|a| a.epoch == epoch)
            .ok_or("issuer scope unavailable")?;
        read_issuer_roster(&tx, &self.authority, &active, scope, cluster, version)
    }
    /// First profile keeps issuer epoch, policy and scope limits fixed, though
    /// the operator can rotate, regrant or remove principals at receiver open.
    pub(crate) fn provision_issuer(
        &mut self,
        provision: &IssuerProvision,
        principals: &[ProvisionedPrincipal],
    ) -> Result<(), String> {
        self.require_canonical_connection()?;
        if self.engine.is_some()
            || provision.physical_reserve_bytes < RESERVE
            || provision.physical_reserve_bytes >= self.quota
            || provision.aggregate_bytes == 0
            || provision.aggregate_bytes > self.quota - provision.physical_reserve_bytes
            || !(1..=i64::MAX as u64).contains(&provision.restore_epoch)
            || provision.policy_sha256 == [0; 32]
        {
            return Err("unsupported canonical issuer provision".into());
        }
        let requested = Activation {
            epoch: provision.restore_epoch,
            policy: provision.policy_sha256.to_vec(),
            reserve: provision.physical_reserve_bytes,
            aggregate: provision.aggregate_bytes,
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        prepare_issuer_schema(&tx)?;
        let was_active = activation(&tx)?.is_some();
        match activation(&tx)? {
            Some(active) if active != requested => {
                return Err("issuer activation policy, limits or epoch changed".into());
            }
            Some(_) => {}
            None => {
                tx.execute(
                    "INSERT INTO issuer_activation VALUES (1,6,?1,?2,?3,?4)",
                    params![
                        requested.epoch,
                        requested.policy,
                        requested.reserve,
                        requested.aggregate
                    ],
                )
                .map_err(err)?;
            }
        }
        for scope in &provision.scopes {
            if scope.max_bytes == 0 || scope.max_bytes > requested.aggregate || scope.max_rows == 0
            {
                return Err("invalid issuer scope capacity".into());
            }
            let old: Option<(String, u32, u64)> = tx.query_row(
                "SELECT CASE WHEN typeof(origin)='text' AND octet_length(origin) BETWEEN 1 AND 128 THEN origin END,
                 row_limit,byte_limit FROM issuer_scope WHERE epoch=?1 AND name=?2",
                params![requested.epoch, scope.name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional().map_err(err)?;
            if let Some((origin, rows, bytes)) = old {
                if origin != scope.allowed_origin
                    || rows != scope.max_rows
                    || bytes != scope.max_bytes
                {
                    return Err("issuer scope provision changed".into());
                }
            } else {
                tx.execute(
                    "INSERT INTO issuer_scope (epoch,name,origin,row_limit,byte_limit) VALUES (?1,?2,?3,?4,?5)",
                    params![requested.epoch, scope.name, scope.allowed_origin, scope.max_rows, scope.max_bytes],
                ).map_err(err)?;
            }
        }
        audit_rosters(&tx, &self.authority, &requested)?;
        if provision.rosters.len() > 256 {
            return Err("issuer roster retention limit".into());
        }
        let mut seen = BTreeSet::new();
        for roster in &provision.rosters {
            validate_roster(roster)?;
            if !seen.insert((&roster.scope, &roster.cluster_id, roster.version)) {
                return Err("duplicate issuer roster".into());
            }
            let scope = provision
                .scopes
                .iter()
                .find(|scope| scope.name == roster.scope)
                .ok_or("roster scope not provisioned")?;
            if scope.allowed_origin != roster.origin {
                return Err("roster origin mismatch".into());
            }
            provision_roster(&tx, &self.authority, &requested, roster)?;
        }
        let configured: BTreeSet<_> = principals
            .iter()
            .map(|p| p.binding.principal.as_str())
            .collect();
        // An invalid stored key must fail the whole provision, including revocation.
        // A projection keeps the row visible while bounding what SQLite returns.
        let mut prior = tx.prepare(
            "SELECT CASE WHEN typeof(principal)='text' AND octet_length(principal) BETWEEN 1 AND 128
             THEN principal END FROM issuer_principal WHERE epoch=?1 AND active=1 LIMIT ?2",
        ).map_err(err)?;
        let active = prior
            .query_map(
                params![requested.epoch, MAX_PERSISTED_PRINCIPALS + 1],
                |row| row.get::<_, Option<String>>(0),
            )
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        drop(prior);
        if active.len() as u64 > MAX_PERSISTED_PRINCIPALS {
            return Err("issuer principal retention limit".into());
        }
        for principal in active {
            let principal = principal
                .filter(|name| roster_id(name))
                .ok_or("invalid persisted issuer principal")?;
            if !configured.contains(principal.as_str()) {
                tx.execute(
                    "UPDATE issuer_principal SET active=0 WHERE epoch=?1 AND principal=?2",
                    params![requested.epoch, principal],
                )
                .map_err(err)?;
            }
        }
        for principal in principals {
            provision_principal(&tx, requested.epoch, principal)?;
        }
        let scope_count: u64 = tx
            .query_row("SELECT count(*) FROM issuer_scope", [], |r| r.get(0))
            .map_err(err)?;
        let principal_count: u64 = tx
            .query_row("SELECT count(*) FROM issuer_principal", [], |r| r.get(0))
            .map_err(err)?;
        if scope_count > MAX_PERSISTED_SCOPES || principal_count > MAX_PERSISTED_PRINCIPALS {
            return Err("issuer provision retention limit".into());
        }
        has_reserved_room(&tx, &self.dir, self.quota, requested.reserve)?;
        provision_physical_reserve(&self.owner_dir, &tx, requested.reserve, !was_active)?;
        tx.commit().map_err(err)?;
        self.issuer_storage_provisioned = true;
        Ok(())
    }

    pub(crate) fn issue_evidence_record(
        &mut self,
        peer: &Binding,
        request: &Request,
    ) -> Result<Receipt, String> {
        self.require_canonical_connection()?;
        if self.engine.is_some() || self.authority != peer.receiver {
            return Err("issuer request denied".into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(issuer_write_error)?;
        let result = stage_issuance(&tx, peer, request, &self.owner_dir, &self.dir, self.quota);
        finish_transaction(tx, result, &mut self.issuer_rollback_failed)
    }

    pub(crate) fn read_issued_record(
        &mut self,
        peer: &Binding,
        request: &issuer::ReadRecord,
    ) -> Result<issuer::RecordReadback, String> {
        self.require_canonical_connection()?;
        if self.engine.is_some()
            || self.authority != peer.receiver
            || request.receiver != peer.receiver
            || request.scope != peer.scope
            || request.restore_epoch != peer.restore_epoch
            || !(1..=i64::MAX as u64).contains(&request.ordinal)
        {
            return Err("issuer request denied".into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        let result = (|| {
            let active = activation(&tx)?
                .filter(|a| a.epoch == peer.restore_epoch)
                .ok_or("issuer request denied")?;
            let grant = current_grant(&tx, peer)?.ok_or("issuer request denied")?;
            if grant.binding != *peer || !grant.disclose_receipts {
                return Err("issuer request denied".into());
            }
            read_record_in_transaction(&tx, peer, &active, request)
        })();
        finish_transaction(tx, result, &mut self.issuer_rollback_failed)
    }

    #[cfg(test)]
    pub(crate) fn refuse_issuer_rollback(
        &mut self,
    ) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let refused = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&refused);
        self.conn
            .authorizer(Some(move |context: AuthContext<'_>| {
                if matches!(
                    context.action,
                    AuthAction::Transaction {
                        operation: TransactionOperation::Rollback
                    }
                ) {
                    count.fetch_add(1, Ordering::SeqCst);
                    Authorization::Deny
                } else {
                    Authorization::Allow
                }
            }))
            .unwrap();
        refused
    }

    #[cfg(test)]
    pub(crate) fn replace_issuer_record_bytes(&mut self, receipt: &Receipt, bytes: &[u8]) {
        assert_eq!(
            self.conn
                .execute(
                    "UPDATE issuer_record SET body=?1 WHERE epoch=?2 AND scope=?3 AND ordinal=?4",
                    params![bytes, receipt.restore_epoch, receipt.scope, receipt.ordinal],
                )
                .unwrap(),
            1
        );
    }

    #[cfg(test)]
    pub(crate) fn replace_issuer_receipt(&mut self, row_ordinal: u64, receipt: &Receipt) {
        let payload = serde_json::to_string(receipt).unwrap();
        assert_eq!(self.conn.execute(
            "UPDATE issuer_record SET receipt=?1 WHERE epoch=?2 AND scope=?3 AND ordinal=?4",
            params![payload, receipt.restore_epoch, receipt.scope, row_ordinal],
        ).unwrap(), 1);
    }
}

struct StoredPrincipal {
    scope: String,
    generation: u64,
    digest: Vec<u8>,
    active: bool,
    submit: bool,
    disclose: bool,
    freeze: bool,
    seal_review: bool,
    accept_review: bool,
    review_actor: Option<Vec<u8>>,
    review_team: Option<Vec<u8>>,
}

fn stage_issuance(
    tx: &Transaction<'_>,
    peer: &Binding,
    request: &Request,
    owner_dir: &std::os::fd::OwnedFd,
    dir: &Path,
    quota: u64,
) -> Result<Receipt, String> {
    let active = activation(tx)?
        .filter(|a| a.epoch == peer.restore_epoch)
        .ok_or("issuer request denied")?;
    let grant = current_grant(tx, peer)?.ok_or("issuer request denied")?;
    let scope = tx.query_row(
        "SELECT CASE WHEN typeof(origin)='text' AND octet_length(origin) BETWEEN 1 AND 128 THEN origin END,
         row_limit,byte_limit,frontier,used_bytes FROM issuer_scope WHERE epoch=?1 AND name=?2",
        params![active.epoch, peer.scope],
        |row| Ok(Scope {
            origin: row.get(0)?, row_limit: row.get(1)?, byte_limit: row.get(2)?,
            frontier: row.get(3)?, used_bytes: row.get(4)?,
        }),
    ).optional().map_err(err)?.ok_or("issuer request denied")?;
    let decision = issuer::decide(peer, &grant, request, scope.frontier, |key| {
        let found: Option<(Vec<u8>, u64)> = tx
            .query_row(
                "SELECT CASE WHEN typeof(request_sha256)='blob' AND octet_length(request_sha256)=32
                 THEN request_sha256 END,ordinal FROM issuer_record
             WHERE epoch=?1 AND scope=?2 AND principal=?3 AND command_id=?4",
                params![key.restore_epoch, key.scope, key.principal, key.command_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|_| issuer::Error::ReceiptUnavailable)?;
        found
            .map(|(digest, ordinal)| {
                Ok(Prior {
                    request_digest: digest
                        .try_into()
                        .map_err(|_| issuer::Error::InconsistentReceipt)?,
                    ordinal,
                })
            })
            .transpose()
    })
    .map_err(issuer_error)?;
    let (command_sha256, ordinal) = match decision {
        Decision::Replay(prior) => {
            let readback = read_record_in_transaction(
                tx,
                peer,
                &active,
                &issuer::ReadRecord {
                    kind: request.kind,
                    ordinal: prior.ordinal,
                    receiver: peer.receiver.clone(),
                    scope: peer.scope.clone(),
                    restore_epoch: active.epoch,
                    record_sha256: Sha256::digest(&request.canonical_record).into(),
                },
            )
            .map_err(|_| "issuer receipt mismatch")?;
            let receipt = readback.receipt;
            if receipt.principal != peer.principal
                || receipt.command_id != request.command_id
                || receipt.source != request.source
                || readback.canonical_record != request.canonical_record
            {
                return Err("issuer receipt mismatch".into());
            }
            return Ok(receipt);
        }
        Decision::Commit {
            request_digest,
            ordinal,
        } => (request_digest, ordinal),
    };
    let reserve_guard = verify_reserve(tx, owner_dir)?;
    if ordinal > u64::from(scope.row_limit)
        || request.canonical_record.len() as u64 > scope.byte_limit.saturating_sub(scope.used_bytes)
    {
        return Err("issuer scope capacity exhausted".into());
    }
    let source = verify_source(tx, &scope, request)?;
    let object_id = validate_record(tx, peer, &active, request, &source)?;
    let receipt = Receipt {
        kind: request.kind,
        receiver: peer.receiver.clone(),
        scope: peer.scope.clone(),
        restore_epoch: active.epoch,
        principal: peer.principal.clone(),
        command_id: request.command_id.clone(),
        ordinal,
        record_sha256: Sha256::digest(&request.canonical_record).into(),
        policy_sha256: active
            .policy
            .try_into()
            .map_err(|_| "issuer policy identity mismatch")?,
        source: request.source.clone(),
    };
    let payload = serde_json::to_string(&receipt).map_err(err)?;
    let used = (request.canonical_record.len() + payload.len()) as u64;
    let total: u64 = tx
        .query_row(
            "SELECT coalesce(sum(used_bytes),0) FROM issuer_scope WHERE epoch=?1",
            [active.epoch],
            |r| r.get(0),
        )
        .map_err(err)?;
    if used > scope.byte_limit.saturating_sub(scope.used_bytes)
        || used > active.aggregate.saturating_sub(total)
    {
        return Err("issuer storage capacity exhausted".into());
    }
    tx.execute(
        "INSERT INTO issuer_record VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            active.epoch,
            peer.scope,
            ordinal,
            request.kind.tag(),
            peer.principal,
            request.command_id,
            command_sha256.as_slice(),
            receipt.record_sha256.as_slice(),
            object_id,
            request.canonical_record,
            payload
        ],
    )
    .map_err(issuer_write_error)?;
    let updated = tx.execute(
        "UPDATE issuer_scope SET frontier=?1,used_bytes=used_bytes+?2 WHERE epoch=?3 AND name=?4 AND frontier=?5",
        params![ordinal, used, active.epoch, peer.scope, scope.frontier],
    ).map_err(issuer_write_error)?;
    if updated != 1 {
        return Err("stale issuer frontier".into());
    }
    has_reserved_room(tx, dir, quota, active.reserve)?;
    tx.execute_batch("COMMIT").map_err(issuer_write_error)?;
    drop(reserve_guard);
    Ok(receipt)
}

// SQLite can already have rolled back a failed statement. Otherwise finish the
// transaction explicitly so a failed rollback cannot be discarded by Drop.
fn finish_transaction<T>(
    mut tx: Transaction<'_>,
    result: Result<T, String>,
    rollback_failed: &mut bool,
) -> Result<T, String> {
    if tx.is_autocommit() {
        return result;
    }
    tx.set_drop_behavior(DropBehavior::Ignore);
    if let Err(error) = tx.rollback() {
        *rollback_failed = true;
        return Err(format!(
            "issuer transaction rollback failed; canonical storage requires restart: {error}"
        ));
    }
    result
}

fn provision_principal(
    tx: &Transaction<'_>,
    epoch: u64,
    principal: &ProvisionedPrincipal,
) -> Result<(), String> {
    let b = &principal.binding;
    if b.restore_epoch != epoch || !(1..=i64::MAX as u64).contains(&b.credential_generation) {
        return Err("invalid issuer credential generation".into());
    }
    let old: Option<StoredPrincipal> = tx
        .query_row(
        "SELECT CASE WHEN typeof(scope)='text' AND octet_length(scope) BETWEEN 1 AND 128 THEN scope END,
         generation,CASE WHEN typeof(credential_sha256)='blob' AND octet_length(credential_sha256)=32
             THEN credential_sha256 END,active,can_submit,can_disclose,can_freeze,can_seal_review,can_accept_review,
         CASE WHEN review_actor IS NULL OR (typeof(review_actor)='blob' AND octet_length(review_actor)=32)
             THEN review_actor ELSE 0 END,
         CASE WHEN review_team IS NULL OR (typeof(review_team)='blob' AND octet_length(review_team)=32)
             THEN review_team ELSE 0 END
         FROM issuer_principal WHERE epoch=?1 AND principal=?2",
            params![epoch, b.principal],
            |r| {
                Ok(StoredPrincipal {
                    scope: r.get(0)?,
                    generation: r.get(1)?,
                    digest: r.get(2)?,
                    active: r.get(3)?,
                    submit: r.get(4)?,
                    disclose: r.get(5)?,
                    freeze: r.get(6)?,
                    seal_review: r.get(7)?,
                    accept_review: r.get(8)?,
                    review_actor: r.get(9)?,
                    review_team: r.get(10)?,
                })
            },
        )
        .optional()
        .map_err(err)?;
    if let Some(StoredPrincipal {
        scope,
        generation,
        digest,
        active,
        submit,
        disclose,
        freeze,
        seal_review,
        accept_review,
        review_actor,
        review_team,
    }) = old
    {
        if scope != b.scope || b.credential_generation < generation {
            return Err("issuer principal scope or generation moved backward".into());
        }
        if generation == b.credential_generation {
            if !active
                || digest != principal.credential_sha256
                || submit != principal.can_submit_corpus
                || disclose != principal.disclose_receipts
                || freeze != principal.can_freeze_snapshot
                || seal_review != principal.can_seal_review
                || accept_review != principal.can_accept_review
                || review_actor.as_deref()
                    != principal.review_author.as_ref().map(|a| a.actor.as_slice())
                || review_team.as_deref()
                    != principal.review_author.as_ref().map(|a| a.team.as_slice())
            {
                return Err("issuer principal change requires new generation".into());
            }
            return Ok(());
        }
        if digest == principal.credential_sha256 {
            return Err("issuer credential rotation requires a distinct credential".into());
        }
    }
    tx.execute(
        "INSERT INTO issuer_principal VALUES (?1,?2,?3,?4,?5,1,?6,?7,?8,?9,?10,?11,?12)
         ON CONFLICT(epoch,principal) DO UPDATE SET generation=excluded.generation,
         credential_sha256=excluded.credential_sha256,active=1,
         can_submit=excluded.can_submit,can_freeze=excluded.can_freeze,can_seal_review=excluded.can_seal_review,
         can_accept_review=excluded.can_accept_review,can_disclose=excluded.can_disclose,
         review_actor=excluded.review_actor,review_team=excluded.review_team",
        params![
            epoch,
            b.principal,
            b.scope,
            b.credential_generation,
            principal.credential_sha256.as_slice(),
            principal.can_submit_corpus,
            principal.can_freeze_snapshot,
            principal.can_seal_review,
            principal.can_accept_review,
            principal.disclose_receipts,
            principal.review_author.as_ref().map(|a| a.actor.as_slice()),
            principal.review_author.as_ref().map(|a| a.team.as_slice())
        ],
    )
    .map_err(err)?;
    Ok(())
}

fn current_grant(tx: &Transaction<'_>, peer: &Binding) -> Result<Option<Grant>, String> {
    tx.query_row(
        "SELECT p.can_submit,p.can_disclose,p.can_freeze,p.review_actor IS NOT NULL,p.can_seal_review,p.can_accept_review
         FROM issuer_principal AS p JOIN meta AS m ON m.key='authority' AND m.value=?5
         WHERE p.epoch=?1 AND p.principal=?2 AND p.active=1 AND p.scope=?3 AND p.generation=?4
         AND p.can_submit IN (0,1) AND p.can_disclose IN (0,1) AND p.can_freeze IN (0,1)
         AND p.can_seal_review IN (0,1) AND p.can_accept_review IN (0,1)",
        params![
            peer.restore_epoch,
            peer.principal,
            peer.scope,
            peer.credential_generation,
            peer.receiver
        ],
        |r| {
            Ok(Grant {
                binding: peer.clone(),
                active: true,
                submit_corpus: r.get(0)?,
                disclose_receipts: r.get(1)?,
                freeze_snapshot: r.get(2)?,
                write_review: r.get(3)?,
                seal_review: r.get(4)?,
                accept_review: r.get(5)?,
            })
        },
    )
    .optional()
    .map_err(err)
}

fn read_record_in_transaction(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &issuer::ReadRecord,
) -> Result<issuer::RecordReadback, String> {
    let result = tx.query_row(
            "SELECT r.body,r.receipt,r.ordinal,r.principal,r.command_id,s.frontier FROM issuer_record AS r
             JOIN issuer_scope AS s ON s.epoch=r.epoch AND s.name=r.scope
             WHERE r.epoch=?1 AND r.scope=?2 AND r.kind=?3 AND r.record_sha256=?4 AND r.ordinal=?5
             AND typeof(r.body)='blob' AND octet_length(r.body) BETWEEN 1 AND ?6
             AND typeof(r.receipt)='text' AND octet_length(r.receipt) BETWEEN 1 AND 4096
             AND typeof(r.principal)='text' AND octet_length(r.principal) BETWEEN 1 AND 128
             AND typeof(r.command_id)='text' AND octet_length(r.command_id) BETWEEN 1 AND 128",
            params![active.epoch, peer.scope, request.kind.tag(), request.record_sha256.as_slice(), request.ordinal, issuer::MAX_RECORD_BYTES],
            |r| Ok(StoredRecord { body: r.get(0)?, receipt: r.get(1)?, ordinal: r.get(2)?, principal: r.get(3)?,
                command_id: r.get(4)?, frontier: r.get(5)? }),
        ).optional().map_err(err)?;
    let StoredRecord {
        body: canonical_record,
        receipt: saved,
        ordinal,
        principal,
        command_id,
        frontier,
    } = result.ok_or("issuer record unavailable")?;
    let receipt: Receipt =
        serde_json::from_str(&saved).map_err(|_| "issuer receipt unavailable")?;
    let digest: [u8; 32] = Sha256::digest(&canonical_record).into();
    if digest != request.record_sha256
        || receipt.record_sha256 != request.record_sha256
        || receipt.kind != request.kind
        || receipt.receiver != peer.receiver
        || receipt.scope != peer.scope
        || receipt.restore_epoch != active.epoch
        || receipt.ordinal != ordinal
        || !(1..=frontier).contains(&ordinal)
        || receipt.principal != principal
        || receipt.command_id != command_id
        || receipt.policy_sha256.as_slice() != active.policy.as_slice()
    {
        return Err("issuer record unavailable".into());
    }
    Ok(issuer::RecordReadback {
        receipt,
        canonical_record,
    })
}

struct StoredRecord {
    body: Vec<u8>,
    receipt: String,
    ordinal: u64,
    principal: String,
    command_id: String,
    frontier: u64,
}

struct Scope {
    origin: String,
    row_limit: u32,
    byte_limit: u64,
    frontier: u64,
    used_bytes: u64,
}

struct RetainedSource {
    raw: Vec<u8>,
    digest: [u8; 32],
}

fn retained_source(
    tx: &Transaction<'_>,
    origin: &str,
    source_id: u64,
) -> Result<RetainedSource, String> {
    if !(1..=i64::MAX as u64).contains(&source_id) {
        return Err("issuer source unavailable".into());
    }
    let original: Option<(Vec<u8>, String)> = tx
        .query_row(
            "SELECT raw,raw_hash FROM records WHERE published=1 AND origin=?1 AND source_id=?2
         AND raw_len BETWEEN 1 AND ?3 AND typeof(raw)='blob' AND octet_length(raw)=raw_len
         AND typeof(raw_hash)='text' AND octet_length(raw_hash)=64",
            params![origin, source_id, observation::MAX_FRAME],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(err)?;
    let (raw, stored_hash) = original.ok_or("issuer source unavailable")?;
    let digest: [u8; 32] = Sha256::digest(&raw).into();
    if super::digest(&raw) != stored_hash {
        return Err("issuer source unavailable".into());
    }
    Ok(RetainedSource { raw, digest })
}

fn verify_source(
    tx: &Transaction<'_>,
    scope: &Scope,
    request: &Request,
) -> Result<RetainedSource, String> {
    if request.source.origin != scope.origin {
        return Err("issuer source unavailable".into());
    }
    let source = retained_source(tx, &scope.origin, request.source.source_id)?;
    if source.digest != request.source.sha256 {
        return Err("issuer source unavailable".into());
    }
    Ok(source)
}

fn validate_record(
    tx: &Transaction<'_>,
    peer: &Binding,
    active: &Activation,
    request: &Request,
    source: &RetainedSource,
) -> Result<Option<String>, String> {
    use fabric_corpus::portable::{decode_attestation, decode_relation, decode_revision};
    let bytes = &request.canonical_record;
    match request.kind {
        RecordKind::FrozenSnapshot => {
            snapshot::validate(tx, peer, active, request, source).map(Some)
        }
        RecordKind::ReviewContribution => {
            review::validate(tx, peer, active, request, source).map(Some)
        }
        RecordKind::ReviewSeal => {
            review::validate_seal(tx, peer, active, request, source).map(Some)
        }
        RecordKind::ProposalAcceptance => {
            review::validate_acceptance(tx, peer, active, request, source).map(Some)
        }
        RecordKind::Revision => {
            let revision = decode_revision(bytes).map_err(|_| "invalid issuer revision")?;
            let identity = format!("{}:{}", request.source.origin, request.source.source_id);
            let mut retained = false;
            for claim in &revision.sources {
                if let SourceClaim::Captured {
                    capture_id,
                    artifact_sha256,
                    ..
                } = claim
                {
                    if *artifact_sha256 != source.digest || capture_id != &identity {
                        return Err("issuer captured source mismatch".into());
                    }
                    retained = true;
                }
            }
            if !retained {
                return Err("issuer revision requires a retained original".into());
            }
            validate_parents(tx, peer.restore_epoch, &peer.scope, &revision)?;
            Ok(Some(revision.object_id))
        }
        RecordKind::Relation => {
            let relation = decode_relation(bytes).map_err(|_| "invalid issuer relation")?;
            verify_attribution(peer, &relation.attributed_to)?;
            require_revision(tx, peer, &relation.subject)?;
            require_revision(tx, peer, &relation.object)?;
            Ok(None)
        }
        RecordKind::Attestation => {
            let attestation =
                decode_attestation(bytes).map_err(|_| "invalid issuer attestation")?;
            verify_attribution(peer, &attestation.attributed_to)?;
            require_revision(tx, peer, &attestation.revision)?;
            Ok(None)
        }
    }
}

fn verify_attribution(peer: &Binding, attributed_to: &str) -> Result<(), String> {
    if attributed_to != peer.principal {
        return Err("issuer attribution denied".into());
    }
    Ok(())
}

fn require_revision(tx: &Transaction<'_>, peer: &Binding, digest: &[u8; 32]) -> Result<(), String> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM issuer_record WHERE epoch=?1 AND scope=?2 AND kind=?3 AND record_sha256=?4)",
        params![peer.restore_epoch, peer.scope, RecordKind::Revision.tag(), digest.as_slice()],
        |r| r.get(0),
    ).map_err(err)?;
    if !exists {
        return Err("issuer reference denied".into());
    }
    Ok(())
}

fn validate_parents(
    tx: &Transaction<'_>,
    epoch: u64,
    scope: &str,
    revision: &RevisionBody,
) -> Result<(), String> {
    if revision.parents.len() > MAX_PARENTS {
        return Err("issuer parent limit".into());
    }
    let mut statement = tx.prepare_cached("SELECT CASE WHEN typeof(object_id)='text' AND octet_length(object_id) BETWEEN 1 AND ?5
         THEN object_id END FROM issuer_record WHERE epoch=?1 AND scope=?2 AND kind=?3 AND record_sha256=?4").map_err(err)?;
    let mut objects = BTreeMap::new();
    for parent in &revision.parents {
        let object: Option<String> = statement
            .query_row(
                params![
                    epoch,
                    scope,
                    RecordKind::Revision.tag(),
                    parent.as_slice(),
                    issuer::MAX_RECORD_BYTES
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        if let Some(object) = object {
            objects.insert(*parent, object);
        }
    }
    revision
        .validate_parents(|parent| objects.get(parent).map(String::as_str))
        .map_err(|_| "issuer revision parent refused".into())
}

fn issuer_error(error: issuer::Error) -> String {
    match error {
        issuer::Error::Denied => "issuer request denied",
        issuer::Error::Invalid => "invalid issuer request",
        issuer::Error::Conflict => "issuer command conflict",
        issuer::Error::StaleFrontier => "stale issuer frontier",
        issuer::Error::Overflow => "issuer frontier exhausted",
        issuer::Error::ReceiptUnavailable | issuer::Error::InconsistentReceipt => {
            "issuer receipt unavailable"
        }
    }
    .into()
}

#[cfg(test)]
mod roster_read_tests {
    use super::*;

    #[test]
    fn bounded_roster_read_distinguishes_missing_and_corruption() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute(
            "INSERT INTO issuer_scope(epoch,name,origin,row_limit,byte_limit) VALUES(1,'scope','origin',1,10000)",
            [],
        ).unwrap();
        let active = Activation {
            epoch: 1,
            policy: vec![3; 32],
            reserve: 1024,
            aggregate: 10_000,
        };
        let roster = IssuerRoster {
            scope: "scope".into(),
            origin: "origin".into(),
            producer: "producer".into(),
            cluster_id: "cluster".into(),
            version: 1,
            cases: vec!["a".into(), "b".into()],
            definition: snapshot::test_definition(),
        };
        let tx = db.transaction().unwrap();
        provision_roster(&tx, "receiver", &active, &roster).unwrap();
        let (old, original) = read_issuer_roster(&tx, "receiver", &active, "scope", "cluster", 1)
            .unwrap()
            .unwrap();
        assert_eq!(old, roster);
        assert_eq!(original.ordinal, 1);
        assert!(read_issuer_roster(&tx, "other-receiver", &active, "scope", "cluster", 1).is_err());
        assert!(
            read_issuer_roster(&tx, "receiver", &active, "scope", "cluster", 2)
                .unwrap()
                .is_none()
        );
        provision_roster(&tx, "receiver", &active, &roster).unwrap();
        let mut second = roster.clone();
        second.version = 2;
        assert!(provision_roster(&tx, "receiver", &active, &second).is_err());
        tx.commit().unwrap();

        for sql in [
            "UPDATE issuer_record SET body=zeroblob(4097)",
            "UPDATE issuer_record SET receipt=printf('%4097s','x')",
            "UPDATE issuer_record SET record_sha256=zeroblob(32)",
            "UPDATE issuer_record SET request_sha256=zeroblob(32)",
            "UPDATE issuer_record SET ordinal=2",
            "UPDATE issuer_scope SET origin='other'",
        ] {
            let tx = db.transaction().unwrap();
            tx.execute(sql, []).unwrap();
            assert!(
                read_issuer_roster(&tx, "receiver", &active, "scope", "cluster", 1).is_err(),
                "{sql}"
            );
            tx.rollback().unwrap();
        }
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO issuer_scope(epoch,name,origin,row_limit,byte_limit) VALUES(1,?1,?2,1,10000)",
            params!["another", "origin"]).unwrap();
        // Preserve the global count while shifting one unbacked row across scopes.
        tx.execute("UPDATE issuer_scope SET roster_count=1-roster_count", [])
            .unwrap();
        assert!(audit_rosters(&tx, "receiver", &active).is_err());
        tx.rollback().unwrap();

        let tx = db.transaction().unwrap();
        tx.execute("DELETE FROM issuer_record", []).unwrap();
        assert!(audit_rosters(&tx, "receiver", &active).is_err());
        tx.rollback().unwrap();
        let tx = db.transaction().unwrap();
        audit_rosters(&tx, "receiver", &active).unwrap();
        assert_eq!(
            read_issuer_roster(&tx, "receiver", &active, "scope", "cluster", 1).unwrap(),
            Some((roster, original))
        );
    }

    #[test]
    fn malformed_active_principal_rolls_back_reprovision() {
        use crate::issuer_config::IssuerScope;

        let scratch = std::env::var_os("TMPDIR").expect("disk-backed test scratch");
        let temp = tempfile::tempdir_in(scratch).unwrap();
        let mut ledger = Ledger::open(&temp.path().join("ledger"), 32 * 1024 * 1024).unwrap();
        let mut profile = IssuerProvision {
            restore_epoch: 1,
            policy_sha256: [7; 32],
            physical_reserve_bytes: 512 * 1024,
            aggregate_bytes: 1024 * 1024,
            scopes: vec![IssuerScope {
                name: "initial".into(),
                allowed_origin: "origin".into(),
                max_bytes: 4096,
                max_rows: 2,
                principals: vec![],
            }],
            rosters: vec![],
        };
        ledger.provision_issuer(&profile, &[]).unwrap();
        let mut new_scope = profile.scopes[0].clone();
        new_scope.name = "later".into();
        profile.scopes.push(new_scope);

        for name in ["é".repeat(128), "bad/principal".to_owned()] {
            ledger.conn.execute(
                "INSERT INTO issuer_principal VALUES (1,?1,'initial',1,zeroblob(32),1,0,0,0,0,0,NULL,NULL)",
                [&name],
            ).unwrap();
            assert_eq!(
                ledger.provision_issuer(&profile, &[]).unwrap_err(),
                "invalid persisted issuer principal"
            );
            let scopes: u64 = ledger
                .conn
                .query_row("SELECT count(*) FROM issuer_scope", [], |r| r.get(0))
                .unwrap();
            assert_eq!(scopes, 1, "the newly staged scope must roll back");
            let active: bool = ledger
                .conn
                .query_row(
                    "SELECT active FROM issuer_principal WHERE epoch=1 AND principal=?1",
                    [&name],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(
                active,
                "provision must refuse rather than silently revoking a malformed row"
            );
            ledger
                .conn
                .execute(
                    "DELETE FROM issuer_principal WHERE epoch=1 AND principal=?1",
                    [&name],
                )
                .unwrap();
        }
        ledger.provision_issuer(&profile, &[]).unwrap();
    }

    #[test]
    fn old_private_issuer_schema_requires_explicit_migration() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE issuer_activation(singleton INTEGER PRIMARY KEY); INSERT INTO issuer_activation VALUES(1);")
            .unwrap();
        let tx = db.transaction().unwrap();
        assert_eq!(
            prepare_issuer_schema(&tx).unwrap_err(),
            "issuer schema requires reviewed migration"
        );
        let retained: u32 = tx
            .query_row("SELECT singleton FROM issuer_activation", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(retained, 1);
    }
}
