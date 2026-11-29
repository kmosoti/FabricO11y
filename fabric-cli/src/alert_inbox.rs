//! One bounded poll. Output may be replayed after a crash before checkpoint sync.
use fabric::canonical::{self, AlertInboxCheckpoint, AlertInboxEntry, Request, Response};
use rustix::fs::{self as rfs, FlockOperation, Mode, OFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Write},
    net::SocketAddr,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_CHECKPOINT: usize = 4096;
#[derive(Debug, clap::Args)]
pub(super) struct Args {
    /// Explicit loopback address:port; use a separately secured tunnel when needed.
    #[arg(long)]
    endpoint: String,
    /// Dedicated alert-reader credential, never a generic reader credential.
    #[arg(long)]
    credential_file: PathBuf,
    /// Exact authority ID expected from the grant-bound server response.
    #[arg(long)]
    expected_authority: String,
    /// Exact provision ID expected from the grant-bound server response.
    #[arg(long)]
    expected_provision: String,
    /// Private checkpoint file in an existing private directory on disk.
    /// A crash after output flush can replay entries; deduplicate by event ID.
    #[arg(long)]
    checkpoint: PathBuf,
    /// Entries per poll, between 1 and 4.
    #[arg(long, default_value_t = 4)]
    limit: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u32,
    endpoint: String,
    authority: String,
    principal: String,
    provision: String,
    last: AlertInboxCheckpoint,
}
#[derive(Serialize)]
struct Poll<'a> {
    version: u32,
    authority: &'a str,
    provision: &'a str,
    through: u64,
    entries: &'a [AlertInboxEntry],
    more: bool,
}
fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}
fn valid_event(s: &str) -> bool {
    s.strip_prefix("alert-v1:").is_some_and(|d| {
        d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn validate_checkpoint(
    c: &Checkpoint,
    endpoint: &str,
    authority: &str,
    provision: &str,
) -> Result<(), String> {
    if c.version != 1
        || c.endpoint != endpoint
        || c.authority != authority
        || c.provision != provision
        || !valid_id(&c.principal)
        || c.last.ordinal == 0
        || !valid_event(&c.last.event_id)
    {
        return Err("invalid or mismatched checkpoint".into());
    }
    Ok(())
}
fn private_file(file: &File) -> Result<(), String> {
    let meta = file.metadata().map_err(|_| "checkpoint metadata")?;
    if !meta.is_file()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
    {
        return Err("checkpoint file must be private and owned".into());
    }
    Ok(())
}
struct StateDir {
    dir: File,
    name: String,
    _lock: File,
}
impl StateDir {
    fn open(path: &Path) -> Result<Self, String> {
        let resolved = fabric_store::validate_non_tmp_path_on_disk(path)
            .map_err(|_| "invalid checkpoint path")?;
        if resolved != path {
            return Err("checkpoint path must not contain symlinks or traversal".into());
        }
        let path = resolved;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("invalid checkpoint filename")?;
        if !valid_id(name) || name.starts_with('.') || name.len() > 96 {
            return Err("invalid checkpoint filename".into());
        }
        let parent = path.parent().ok_or("invalid checkpoint parent")?;
        let fd = rfs::openat2(
            rfs::CWD,
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            rfs::ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|_| "checkpoint directory unavailable")?;
        let dir = File::from(fd);
        let meta = dir
            .metadata()
            .map_err(|_| "checkpoint directory unavailable")?;
        if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err("checkpoint directory must be private and owned".into());
        }
        let fs = rfs::fstatfs(&dir).map_err(|_| "checkpoint filesystem unavailable")?;
        if matches!(fs.f_type as u64, 0x0102_1994 | 0x8584_58f6) {
            return Err("checkpoint filesystem must be disk backed".into());
        }
        let lock_name = format!(".{name}.lock");
        let lock = rfs::openat(
            &dir,
            lock_name.as_str(),
            OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|_| "checkpoint lock unavailable")?;
        let lock = File::from(lock);
        private_file(&lock)?;
        rfs::flock(&lock, FlockOperation::NonBlockingLockExclusive)
            .map_err(|_| "checkpoint already in use")?;
        Ok(Self {
            dir,
            name: name.into(),
            _lock: lock,
        })
    }
    fn load(&self) -> Result<Option<Checkpoint>, String> {
        let fd = match rfs::openat(
            &self.dir,
            self.name.as_str(),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(_) => return Err("checkpoint unavailable".into()),
        };
        let file = File::from(fd);
        private_file(&file)?;
        let mut bytes = Vec::new();
        file.take((MAX_CHECKPOINT + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "checkpoint read failed")?;
        if bytes.len() > MAX_CHECKPOINT {
            return Err("checkpoint too large".into());
        }
        let c: Checkpoint = serde_json::from_slice(&bytes).map_err(|_| "invalid checkpoint")?;
        if serde_json::to_vec(&c).map_err(|_| "invalid checkpoint")? != bytes {
            return Err("noncanonical checkpoint".into());
        }
        Ok(Some(c))
    }
    fn store(&self, checkpoint: &Checkpoint) -> Result<(), String> {
        let bytes = serde_json::to_vec(checkpoint).map_err(|_| "checkpoint encoding failed")?;
        if bytes.len() > MAX_CHECKPOINT {
            return Err("checkpoint too large".into());
        }
        let temp = format!(".{}.{}.tmp", self.name, canonical::random_nonce_hex()?);
        let fd = rfs::openat(
            &self.dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|_| "checkpoint staging failed")?;
        let mut file = File::from(fd);
        let result = (|| {
            private_file(&file)?;
            file.write_all(&bytes)
                .map_err(|_| "checkpoint write failed")?;
            file.sync_all().map_err(|_| "checkpoint file sync failed")?;
            rfs::renameat(&self.dir, temp.as_str(), &self.dir, self.name.as_str())
                .map_err(|_| "checkpoint rename failed")?;
            self.dir
                .sync_all()
                .map_err(|_| "checkpoint may be visible but directory durability is uncertain")?;
            Ok(())
        })();
        if result.is_err() {
            let _ = rfs::unlinkat(&self.dir, temp.as_str(), rfs::AtFlags::empty());
        }
        result
    }
}
pub(super) fn run(args: &Args, non_json: bool) -> Result<(), String> {
    if non_json {
        return Err("alert-inbox requires JSON output".into());
    }
    if !(1..=4).contains(&args.limit)
        || !valid_id(&args.expected_authority)
        || !valid_id(&args.expected_provision)
    {
        return Err("invalid alert inbox arguments".into());
    }
    let address: SocketAddr = args
        .endpoint
        .parse()
        .map_err(|_| "expected loopback address:port")?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("expected loopback address:port".into());
    }
    let endpoint = address.to_string();
    fabric_store::validate_non_tmp_path_on_disk(&args.credential_file)
        .map_err(|_| "alert credential unavailable")?;
    let credential = fabric::query::read_credential_file(&args.credential_file)
        .map_err(|_| "alert credential unavailable")?;
    if std::fs::canonicalize(&args.credential_file)
        .ok()
        .is_some_and(|credential| credential == args.checkpoint)
    {
        return Err("checkpoint cannot replace credential".into());
    }
    let state = StateDir::open(&args.checkpoint)?;
    let previous = state.load()?;
    if let Some(c) = &previous {
        validate_checkpoint(
            c,
            &endpoint,
            &args.expected_authority,
            &args.expected_provision,
        )?;
    }
    let request = if let Some(c) = &previous {
        Request::AlertInboxResumeBound {
            limit: args.limit,
            checkpoint: c.last.clone(),
        }
    } else {
        Request::AlertInboxPageBound { limit: args.limit }
    };
    let response = fabric::query::Client::new(endpoint.clone(), credential)
        .exchange(&request, Instant::now() + Duration::from_secs(10))
        .map_err(|_| "alert inbox unavailable")?;
    let (authority, principal, provision, through, entries, next_cursor) = match response {
        Response::AlertInboxResumeGap => {
            return Err("alert inbox resume gap; checkpoint retained".into());
        }
        Response::AlertInboxPageBound {
            version: 1,
            authority,
            principal,
            provision,
            through,
            entries,
            next_cursor,
        } => (
            authority,
            principal,
            provision,
            through,
            entries,
            next_cursor,
        ),
        _ => return Err("alert inbox response unavailable".into()),
    };
    if authority != args.expected_authority
        || provision != args.expected_provision
        || !valid_id(&principal)
        || previous.as_ref().is_some_and(|c| c.principal != principal)
    {
        return Err("alert inbox identity mismatch".into());
    }
    let after = previous.as_ref().map_or(0, |c| c.last.ordinal);
    if entries.len() > args.limit as usize || through < after {
        return Err("invalid alert inbox page".into());
    }
    let mut end = after;
    for e in &entries {
        end = end.checked_add(1).ok_or("invalid alert inbox page")?;
        if e.ordinal != end || end > through || !valid_event(&e.event_id) {
            return Err("invalid alert inbox page".into());
        }
    }
    if entries.is_empty() && end < through {
        return Err("invalid alert inbox page".into());
    }
    if (end < through) != next_cursor.is_some()
        || next_cursor
            .as_ref()
            .is_some_and(|c| c.is_empty() || c.len() > 4096)
    {
        return Err("invalid alert inbox page".into());
    }
    let out = serde_json::to_vec(&Poll {
        version: 1,
        authority: &authority,
        provision: &provision,
        through,
        entries: &entries,
        more: end < through,
    })
    .map_err(|_| "alert inbox encoding failed")?;
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(&out)
        .and_then(|_| stdout.write_all(b"\n"))
        .and_then(|_| stdout.flush())
        .map_err(|_| "alert inbox output failed")?;
    if let Some(last) = entries.last() {
        state.store(&Checkpoint {
            version: 1,
            endpoint,
            authority,
            principal,
            provision,
            last: AlertInboxCheckpoint {
                ordinal: last.ordinal,
                event_id: last.event_id.clone(),
                receipt_sha256: last.receipt_sha256,
            },
        })?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_wrong_checkpoint_identity_and_bad_event() {
        let mut c = Checkpoint {
            version: 1,
            endpoint: "127.0.0.1:1".into(),
            authority: "authority".into(),
            principal: "alice".into(),
            provision: "p".into(),
            last: AlertInboxCheckpoint {
                ordinal: 1,
                event_id: format!("alert-v1:{}", "a".repeat(64)),
                receipt_sha256: [1; 32],
            },
        };
        assert!(validate_checkpoint(&c, "127.0.0.1:1", "authority", "p").is_ok());
        assert!(validate_checkpoint(&c, "127.0.0.1:1", "other", "p").is_err());
        assert!(validate_checkpoint(&c, "127.0.0.1:2", "authority", "p").is_err());
        assert!(validate_checkpoint(&c, "127.0.0.1:1", "authority", "other").is_err());
        c.last.ordinal = 0;
        assert!(validate_checkpoint(&c, "127.0.0.1:1", "authority", "p").is_err());
        c.last.ordinal = 1;
        c.last.event_id.push('x');
        assert!(validate_checkpoint(&c, "127.0.0.1:1", "authority", "p").is_err());
    }
}
