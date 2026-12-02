//! Local reference executor for generated, disposable retention fixtures.

use crate::atomic_fd::open_dir_fd_nofollow;
use crate::olap::{
    Sha256, acquire_maintenance_lock, open_child_dir_nofollow, open_olap_partition_dir_nofollow,
    open_regular_file_in_dir_nofollow, proc_fd_dir_path, retention_publication_pending,
    validate_olap_domain, validate_single_normal_filename,
};
use crate::restored_evidence::{
    ExpectedRestore, MAX_ARTIFACT_BYTES, publish_restore_files, verify_restore_files,
};
use chrono::NaiveDate;
use fabric::observation::Data;
use fabric_core::StorageLayout;
use rustix::fs::{Mode, OFlags, RenameFlags, openat, renameat_with, unlinkat};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fs::{self, File, Metadata};
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const LIMIT: usize = 4096;
const MAPPING: &str = "mapping.json";
const RESTORE: &str = "restore.json";
const INTENT: &str = "pending.json";
const AUDIT: &str = "audit.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    dev: u64,
    ino: u64,
}

impl From<&Metadata> for Identity {
    fn from(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    operation: u64,
    candidate: u64,
    source: Identity,
    origin: String,
    domain: String,
    day: String,
    partition: Identity,
    name: String,
    file: Identity,
    bytes: u64,
    artifact_digest: [u8; 32],
    authority: String,
    archive: Identity,
    version: String,
    object: Identity,
    manifest_digest: [u8; 32],
}

impl Binding {
    fn valid(&self) -> bool {
        self.operation != 0
            && self.candidate != 0
            && self.bytes > 0
            && self.bytes <= MAX_ARTIFACT_BYTES as u64
            && validate_olap_domain(&self.domain).is_ok()
            && self.partition_day().is_ok()
            && self.name.starts_with("part-")
            && self.name.ends_with(".parquet")
            && self.name.len() <= 255
            && validate_single_normal_filename(&self.name, "retention fixture").is_ok()
            && !self.version.is_empty()
            && self.version.len() <= 80
            && self
                .version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }

    fn partition_day(&self) -> Result<NaiveDate, Refusal> {
        let day: NaiveDate = self.day.parse().map_err(|_| Refusal::Mapping)?;
        if day.to_string() != self.day {
            return Err(Refusal::Mapping);
        }
        Ok(day)
    }

    fn archive_expectation(&self) -> ExpectedRestore {
        ExpectedRestore {
            authority: self.authority.clone(),
            origin: self.origin.clone(),
            candidate_id: self.candidate,
            manifest_digest: self.manifest_digest,
            artifact_digest: self.artifact_digest,
        }
    }
}

/// A present binding classifies the complete singleton as protected evidence.
/// The controller records unknown holds as None and keeps the binding absent
/// for mixed or incomplete mappings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    generation: u64,
    binding: Option<Binding>,
    held: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Restored {
    generation: u64,
    binding: Binding,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Audit {
    restored: Restored,
    gap: Data,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Fixture,
    Authority,
    Mapping,
    Hold,
    SourceChanged,
    PendingPublication,
    Archive,
    Restore,
    Reserve,
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    BeforeUnlink,
    AfterUnlink,
    BeforeAudit,
}

struct Roots {
    layout: StorageLayout,
    control: File,
    archive: File,
}

impl Roots {
    fn open(source: &Path, control: &Path, archive: &Path) -> Result<Self, Refusal> {
        let source_dir = open_private_dir(source)?;
        let archive_dir = open_private_dir(archive)?;
        let control_dir = open_private_dir(control)?;
        let source = crate::validate_non_tmp_path_on_disk(source).map_err(|_| Refusal::Fixture)?;
        let archive =
            crate::validate_non_tmp_path_on_disk(archive).map_err(|_| Refusal::Fixture)?;
        let control =
            crate::validate_non_tmp_path_on_disk(control).map_err(|_| Refusal::Fixture)?;
        let source_dev = identity(&source_dir, Refusal::Fixture)?.dev;
        let control_dev = identity(&control_dir, Refusal::Fixture)?.dev;
        let archive_dev = identity(&archive_dir, Refusal::Fixture)?.dev;
        if [&source, &control, &archive]
            .iter()
            .any(|root| !root.starts_with("/data/tmp"))
            || source_dev == control_dev
            || source_dev == archive_dev
            || control_dev == archive_dev
            || [
                (&source, &control),
                (&source, &archive),
                (&control, &archive),
            ]
            .iter()
            .any(|(left, right)| left.starts_with(right) || right.starts_with(left))
        {
            return Err(Refusal::Fixture);
        }
        Ok(Self {
            layout: StorageLayout::new(source).map_err(|_| Refusal::Fixture)?,
            control: control_dir,
            archive: archive_dir,
        })
    }

    fn lock(&self) -> Result<(File, File), Refusal> {
        // Every fixture writer acquires its directory's owner lock, and the
        // executor and restore worker acquire control, archive, then maintenance.
        let control = exclusive(&self.control, "owner.lock", Refusal::Authority)?;
        let archive = exclusive(&self.archive, "owner.lock", Refusal::Archive)?;
        Ok((control, archive))
    }

    fn mapping(&self) -> Result<(Mapping, Binding), Refusal> {
        let mapping: Mapping =
            read_record(&self.control, MAPPING, Refusal::Authority)?.ok_or(Refusal::Authority)?;
        let binding = mapping
            .binding
            .as_ref()
            .filter(|binding| mapping.generation > 0 && binding.valid())
            .cloned()
            .ok_or(Refusal::Mapping)?;
        Ok((mapping, binding))
    }

    fn archive_files(&self, binding: &Binding) -> Result<(File, File), Refusal> {
        if identity(&self.archive, Refusal::Archive)? != binding.archive {
            return Err(Refusal::Archive);
        }
        let object = open_child_dir_nofollow(&self.archive, &binding.version, "archive version")
            .map_err(|_| Refusal::Archive)?
            .ok_or(Refusal::Archive)?;
        if identity(&object, Refusal::Archive)? != binding.object {
            return Err(Refusal::Archive);
        }
        let manifest = open_file(&object, "manifest.json", Refusal::Archive)?;
        let artifact = open_file(&object, "artifact.parquet", Refusal::Archive)?;
        if artifact.metadata().map_err(|_| Refusal::Archive)?.len() != binding.bytes {
            return Err(Refusal::Archive);
        }
        Ok((manifest, artifact))
    }

    fn partition(&self, binding: &Binding) -> Result<(File, Option<File>), Refusal> {
        let source = open_private_dir(self.layout.data_dir())?;
        if identity(&source, Refusal::SourceChanged)? != binding.source {
            return Err(Refusal::SourceChanged);
        }
        let directory = open_olap_partition_dir_nofollow(
            &self.layout,
            &binding.domain,
            binding.partition_day()?,
        )
        .map_err(|_| Refusal::SourceChanged)?
        .ok_or(Refusal::SourceChanged)?;
        if identity(&directory, Refusal::SourceChanged)? != binding.partition {
            return Err(Refusal::SourceChanged);
        }
        let mut entries =
            fs::read_dir(proc_fd_dir_path(&directory)).map_err(|_| Refusal::SourceChanged)?;
        let Some(entry) = entries.next() else {
            return Ok((directory, None));
        };
        let entry = entry.map_err(|_| Refusal::SourceChanged)?;
        if entries.next().is_some() || entry.file_name() != binding.name.as_str() {
            return Err(Refusal::Mapping);
        }
        let (file, meta) = open_regular_file_in_dir_nofollow(&directory, &binding.name, "source")
            .map_err(|_| Refusal::SourceChanged)?
            .ok_or(Refusal::SourceChanged)?;
        if Identity::from(&meta) != binding.file || meta.len() != binding.bytes || meta.nlink() != 1
        {
            return Err(Refusal::SourceChanged);
        }
        verify_digest(&file, &meta, binding)?;
        Ok((directory, Some(file)))
    }

    /// Run by a fresh fixture child process with independently retained digests.
    fn restore(&self) -> Result<(), Refusal> {
        let (_control, _archive) = self.lock()?;
        let (mapping, binding) = self.mapping()?;
        let destination = open_child_dir_nofollow(&self.control, "scratch", "restore scratch")
            .map_err(|_| Refusal::Restore)?
            .ok_or(Refusal::Restore)?;
        let (manifest, artifact) = self.archive_files(&binding)?;
        let expected = binding.archive_expectation();
        let result = publish_restore_files(&manifest, &artifact, &destination, &expected)
            .map_err(|_| Refusal::Restore)?;
        let output = open_file(&destination, &result.basename, Refusal::Restore)?;
        verify_restore_files(Some(&manifest), Some(&output), &expected)
            .map_err(|_| Refusal::Restore)?;
        write_record(
            &self.control,
            RESTORE,
            &Restored {
                generation: mapping.generation,
                binding,
            },
            RenameFlags::empty(),
            Refusal::Restore,
        )
    }

    fn evict(&self, mut checkpoint: impl FnMut(Stage)) -> Result<Audit, Refusal> {
        let (_control, _archive) = self.lock()?;
        let (mapping, binding) = self.mapping()?;
        let maintenance = acquire_maintenance_lock(&self.layout).map_err(|_| Refusal::Pending)?;
        let prior: Option<Audit> = read_record(&self.control, AUDIT, Refusal::Pending)?;
        let pending: Option<Audit> = read_record(&self.control, INTENT, Refusal::Pending)?;
        if prior.is_some() && pending.is_some() {
            return Err(Refusal::Pending);
        }
        let (directory, source) = self.partition(&binding)?;
        if let Some(audit) = prior {
            if source.is_none() && audit.matches(&binding) {
                self.control.sync_all().map_err(|_| Refusal::Pending)?;
                return Ok(audit);
            }
            return Err(Refusal::Pending);
        }
        let (manifest, artifact) = self.archive_files(&binding)?;
        verify_restore_files(
            Some(&manifest),
            Some(&artifact),
            &binding.archive_expectation(),
        )
        .map_err(|_| Refusal::Archive)?;

        if pending
            .as_ref()
            .is_some_and(|audit| !audit.matches(&binding))
        {
            return Err(Refusal::Pending);
        }
        let audit = if let Some(observed) = source {
            authorize(&self.layout, &maintenance, &mapping, &binding)?;
            let restored = Restored {
                generation: mapping.generation,
                binding: binding.clone(),
            };
            let audit = if let Some(audit) = pending.as_ref()
                && audit.restored == restored
            {
                self.control.sync_all().map_err(|_| Refusal::Reserve)?;
                audit.clone()
            } else {
                if read_record::<Restored>(&self.control, RESTORE, Refusal::Restore)?
                    != Some(restored.clone())
                {
                    return Err(Refusal::Restore);
                }
                let audit = Audit {
                    restored,
                    gap: gap(&binding),
                };
                // Reserve the eventual audit's exact inode and bytes before unlink.
                // When the source is present, fresh authority can supersede a
                // prior-generation intent for the same operation and identity.
                let flags = if pending.is_some() {
                    RenameFlags::empty()
                } else {
                    RenameFlags::NOREPLACE
                };
                write_record(&self.control, INTENT, &audit, flags, Refusal::Reserve)?;
                audit
            };
            checkpoint(Stage::BeforeUnlink);
            let (current, pinned) = self.partition(&binding)?;
            if pinned.is_none() {
                return Err(Refusal::SourceChanged);
            }
            unlinkat(
                &current,
                binding.name.as_str(),
                rustix::fs::AtFlags::empty(),
            )
            .map_err(|_| Refusal::Pending)?;
            checkpoint(Stage::AfterUnlink);
            drop(observed);
            drop(pinned);
            audit
        } else {
            let audit = pending.ok_or(Refusal::SourceChanged)?;
            self.control.sync_all().map_err(|_| Refusal::Reserve)?;
            audit
        };
        directory.sync_all().map_err(|_| Refusal::Pending)?;
        checkpoint(Stage::BeforeAudit);
        renameat_with(
            &self.control,
            INTENT,
            &self.control,
            AUDIT,
            RenameFlags::NOREPLACE,
        )
        .map_err(|_| Refusal::Pending)?;
        self.control.sync_all().map_err(|_| Refusal::Pending)?;
        Ok(audit)
    }
}

impl Audit {
    fn matches(&self, binding: &Binding) -> bool {
        self.restored.generation > 0
            && self.restored.binding == *binding
            && self.gap == gap(binding)
    }
}

fn gap(binding: &Binding) -> Data {
    Data::Gap {
        source: binding.origin.clone(),
        reason: format!(
            "archived protected partition {}:{} (operation {})",
            binding.domain, binding.day, binding.operation
        ),
    }
}

fn authorize(
    layout: &StorageLayout,
    maintenance: &crate::olap::MaintenanceLockGuard,
    mapping: &Mapping,
    binding: &Binding,
) -> Result<(), Refusal> {
    if mapping.held != Some(false) {
        return Err(Refusal::Hold);
    }
    if retention_publication_pending(
        layout,
        maintenance,
        &binding.domain,
        binding.partition_day()?,
    )
    .map_err(|_| Refusal::PendingPublication)?
    {
        return Err(Refusal::PendingPublication);
    }
    Ok(())
}

fn verify_digest(file: &File, initial: &Metadata, binding: &Binding) -> Result<(), Refusal> {
    let mut hasher = Sha256::new();
    let mut reader = file.take(binding.bytes + 1);
    let mut chunk = [0; 8192];
    let mut count = 0u64;
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|_| Refusal::SourceChanged)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        hasher.update(&chunk[..n]);
    }
    let after = file.metadata().map_err(|_| Refusal::SourceChanged)?;
    if count != binding.bytes
        || hasher.finish() != binding.artifact_digest
        || after.len() != initial.len()
        || after.nlink() != initial.nlink()
        || after.mtime() != initial.mtime()
        || after.mtime_nsec() != initial.mtime_nsec()
        || after.ctime() != initial.ctime()
        || after.ctime_nsec() != initial.ctime_nsec()
    {
        return Err(Refusal::SourceChanged);
    }
    Ok(())
}

fn open_private_dir(path: &Path) -> Result<File, Refusal> {
    let path = crate::validate_non_tmp_path_on_disk(path).map_err(|_| Refusal::Fixture)?;
    let dir =
        File::from(open_dir_fd_nofollow(&path, "fixture owner").map_err(|_| Refusal::Fixture)?);
    let meta = dir.metadata().map_err(|_| Refusal::Fixture)?;
    if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o777 != 0o700 {
        return Err(Refusal::Fixture);
    }
    Ok(dir)
}

fn identity(file: &File, error: Refusal) -> Result<Identity, Refusal> {
    file.metadata()
        .map(|meta| Identity::from(&meta))
        .map_err(|_| error)
}

fn open_file(directory: &File, name: &str, error: Refusal) -> Result<File, Refusal> {
    open_regular_file_in_dir_nofollow(directory, name, "fixture file")
        .map_err(|_| error)?
        .filter(|(_, meta)| meta.nlink() == 1 && meta.uid() == rustix::process::getuid().as_raw())
        .map(|(file, _)| file)
        .ok_or(error)
}

fn exclusive(directory: &File, name: &str, error: Refusal) -> Result<File, Refusal> {
    let lock = open_file(directory, name, error)?;
    lock.try_lock().map_err(|_| error)?;
    Ok(lock)
}

fn read_record<T: DeserializeOwned>(
    directory: &File,
    name: &str,
    error: Refusal,
) -> Result<Option<T>, Refusal> {
    let Some((file, metadata)) =
        open_regular_file_in_dir_nofollow(directory, name, "fixture record").map_err(|_| error)?
    else {
        return Ok(None);
    };
    if metadata.len() > LIMIT as u64
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::getuid().as_raw()
    {
        return Err(error);
    }
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error)?;
    if bytes.len() != metadata.len() as usize {
        return Err(error);
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|_| error)
}

fn write_record<T: Serialize>(
    directory: &File,
    name: &str,
    record: &T,
    flags: RenameFlags,
    error: Refusal,
) -> Result<(), Refusal> {
    let bytes = serde_json::to_vec(record).map_err(|_| error)?;
    if bytes.len() > LIMIT {
        return Err(error);
    }
    // The private control lock serializes all writers of this staging name.
    // A dead writer may leave this entry; the next attempt clears it.
    let staged = ".new-record";
    match unlinkat(directory, staged, rustix::fs::AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => {}
        Err(_) => return Err(error),
    }
    let fd = openat(
        directory,
        staged,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|_| error)?;
    let mut file = File::from(fd);
    file.write_all(&bytes).map_err(|_| error)?;
    file.sync_all().map_err(|_| error)?;
    renameat_with(directory, staged, directory, name, flags).map_err(|_| error)?;
    directory.sync_all().map_err(|_| error)?;
    Ok(())
}

mod tests;
