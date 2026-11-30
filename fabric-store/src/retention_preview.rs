//! Read-only pressure preview for independently classified local partitions.

use crate::olap::{
    REPLACE_INTENT_FILE, Sha256, open_olap_partition_dir_nofollow,
    open_regular_file_in_dir_nofollow, proc_fd_dir_path, read_retention_snapshot,
    validate_olap_domain, validate_single_normal_filename,
};
use chrono::NaiveDate;
use fabric_core::StorageLayout;
use fabric_core::retention::{self, Budget, Candidate, Decision, Fidelity};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;

const MAX_FILES_PER_PARTITION: usize = 16;
const MAX_HASH_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Protection {
    /// The caller has classified all evidence in this file as unprotected.
    Unprotected,
    Protected,
    ActiveDependency,
    Unknown,
}

#[derive(Clone, Copy, Debug)]
pub struct ExpectedFile<'a> {
    pub name: &'a str,
    pub bytes: u64,
    pub sha256: [u8; 32],
    pub protection: Protection,
}

/// Identity and coverage supplied by the owner of the evidence policy.
#[derive(Clone, Copy, Debug)]
pub struct ExpectedPartition<'a> {
    pub id: u64,
    pub domain: &'a str,
    pub day: NaiveDate,
    pub priority: u16,
    pub files: &'a [ExpectedFile<'a>],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockReason {
    IncompleteMapping,
    Protected,
    ActiveDependency,
    PendingPublication,
    Unavailable,
    ContentChanged,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewDecision {
    Idle,
    ConsiderEviction { id: u64, audit_bytes: u64 },
    Backpressure,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Preview {
    pub decision: PreviewDecision,
    pub blocked: Vec<(u64, BlockReason)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewError {
    InputLimit,
    InvalidExpectation,
    DuplicatePartition,
    DuplicateFile,
    SnapshotUnavailable(String),
    InvalidBudget(retention::Invalid),
}

/// Evaluate named partitions with the existing maintenance lock held shared.
/// The caller supplies the budget and an independent, complete evidence
/// classification. The preview issues no eviction authority and performs no
/// archive publication, rewrite, reclamation or deletion.
pub fn preview_eviction(
    layout: &StorageLayout,
    budget: Budget,
    partitions: &[ExpectedPartition<'_>],
) -> Result<Preview, PreviewError> {
    validate_expectations(partitions)?;
    let snapshot = read_retention_snapshot(layout).map_err(PreviewError::SnapshotUnavailable)?;
    let mut candidates = Vec::new();
    let mut blocked = Vec::new();
    for partition in partitions {
        let assessment = if snapshot
            .pending
            .contains(&(partition.domain.to_owned(), partition.day))
        {
            Err(BlockReason::PendingPublication)
        } else {
            assess_partition(layout, partition)
        };
        match assessment {
            Ok(candidate) => candidates.push(candidate),
            Err(reason) => blocked.push((partition.id, reason)),
        }
    }
    blocked.sort_unstable_by_key(|(id, _)| *id);
    let decision =
        match retention::plan(budget, &candidates).map_err(PreviewError::InvalidBudget)? {
            Decision::Idle => PreviewDecision::Idle,
            Decision::Evict { id, audit } => PreviewDecision::ConsiderEviction {
                id,
                audit_bytes: audit,
            },
            Decision::Backpressure => PreviewDecision::Backpressure,
            Decision::Rewrite { .. } => return Err(PreviewError::InvalidExpectation),
        };
    Ok(Preview { decision, blocked })
}

fn validate_expectations(partitions: &[ExpectedPartition<'_>]) -> Result<(), PreviewError> {
    if partitions.len() > retention::MAX_CANDIDATES {
        return Err(PreviewError::InputLimit);
    }
    let mut ids = BTreeSet::new();
    let mut locations = BTreeSet::new();
    let mut total = 0u64;
    for partition in partitions {
        if partition.id == 0 || validate_olap_domain(partition.domain).is_err() {
            return Err(PreviewError::InvalidExpectation);
        }
        if !ids.insert(partition.id) || !locations.insert((partition.domain, partition.day)) {
            return Err(PreviewError::DuplicatePartition);
        }
        if partition.files.len() > MAX_FILES_PER_PARTITION {
            return Err(PreviewError::InputLimit);
        }
        let mut names = BTreeSet::new();
        for file in partition.files {
            if file.name.len() > 255
                || validate_single_normal_filename(file.name, "retention input").is_err()
            {
                return Err(PreviewError::InvalidExpectation);
            }
            if !names.insert(file.name) {
                return Err(PreviewError::DuplicateFile);
            }
            total = total
                .checked_add(file.bytes)
                .ok_or(PreviewError::InputLimit)?;
        }
    }
    if total > MAX_HASH_BYTES {
        return Err(PreviewError::InputLimit);
    }
    Ok(())
}

fn assess_partition(
    layout: &StorageLayout,
    partition: &ExpectedPartition<'_>,
) -> Result<Candidate, BlockReason> {
    use BlockReason::{
        ActiveDependency, ContentChanged, IncompleteMapping, PendingPublication, Protected,
        Unavailable,
    };

    let directory = open_olap_partition_dir_nofollow(layout, partition.domain, partition.day)
        .map_err(|_| Unavailable)?
        .ok_or(Unavailable)?;
    let initial = directory.metadata().map_err(|_| Unavailable)?;
    let files: BTreeMap<_, _> = partition
        .files
        .iter()
        .map(|file| (file.name, file))
        .collect();
    let names = fs::read_dir(proc_fd_dir_path(&directory)).map_err(|_| Unavailable)?;
    let mut count = 0;
    for entry in names.take(MAX_FILES_PER_PARTITION + 1) {
        let name = entry.map_err(|_| Unavailable)?.file_name();
        let name = name.to_str().ok_or(IncompleteMapping)?;
        if name == REPLACE_INTENT_FILE {
            return Err(PendingPublication);
        }
        if !files.contains_key(name) {
            return Err(IncompleteMapping);
        }
        count += 1;
    }
    if count == 0 || count != files.len() {
        return Err(IncompleteMapping);
    }
    let mut hash = Sha256::new();
    hash.update(b"fabric-retention-preview-partition-v1\0");
    let mut bytes = 0u64;
    for (name, expected) in files {
        match expected.protection {
            Protection::Unprotected => {}
            Protection::Protected => return Err(Protected),
            Protection::ActiveDependency => return Err(ActiveDependency),
            Protection::Unknown => return Err(IncompleteMapping),
        }
        verify_file(&directory, expected)?;
        bytes += expected.bytes;
        hash.update(&(name.len() as u16).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update(&expected.bytes.to_be_bytes());
        hash.update(&expected.sha256);
    }
    if bytes == 0 {
        return Err(IncompleteMapping);
    }
    let current = open_olap_partition_dir_nofollow(layout, partition.domain, partition.day)
        .map_err(|_| Unavailable)?
        .ok_or(ContentChanged)?
        .metadata()
        .map_err(|_| Unavailable)?;
    if !same_metadata(&initial, &current) {
        return Err(ContentChanged);
    }
    Ok(Candidate {
        id: partition.id,
        digest: hash.finish(),
        fidelity: Fidelity::Exact,
        protected: false,
        active_dependency: false,
        bytes,
        priority: partition.priority,
        rewrite_scratch: None,
        archive: None,
    })
}

fn same_metadata(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev()
        && left.ino() == right.ino()
        && left.len() == right.len()
        && left.nlink() == right.nlink()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
        && left.ctime() == right.ctime()
        && left.ctime_nsec() == right.ctime_nsec()
}

fn verify_file(directory: &File, expected: &ExpectedFile<'_>) -> Result<(), BlockReason> {
    use BlockReason::{ContentChanged, Unavailable};

    let (file, initial) =
        open_regular_file_in_dir_nofollow(directory, expected.name, "retention input")
            .map_err(|_| Unavailable)?
            .ok_or(ContentChanged)?;
    if initial.len() != expected.bytes || initial.nlink() != 1 {
        return Err(ContentChanged);
    }
    let mut hash = Sha256::new();
    let mut reader = (&file).take(expected.bytes + 1);
    let mut chunk = [0; 8192];
    let mut bytes = 0u64;
    loop {
        let n = reader.read(&mut chunk).map_err(|_| Unavailable)?;
        if n == 0 {
            break;
        }
        hash.update(&chunk[..n]);
        bytes += n as u64;
    }
    let current = file.metadata().map_err(|_| Unavailable)?;
    if bytes != expected.bytes
        || hash.finish() != expected.sha256
        || !same_metadata(&initial, &current)
    {
        return Err(ContentChanged);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CatalogStore;
    use crate::olap::acquire_maintenance_lock;
    use std::path::PathBuf;

    const DAY_A: &str = "2026-11-27";
    const DAY_B: &str = "2026-11-28";
    const FILE_A: &str = "part-a.parquet";
    const FILE_B: &str = "part-b.parquet";

    fn owner() -> (tempfile::TempDir, StorageLayout) {
        let scratch = std::env::var_os("TMPDIR").expect("disk scratch");
        let root = tempfile::tempdir_in(scratch).unwrap();
        let catalog = CatalogStore::open(root.path().join("store")).unwrap();
        (root, catalog.layout().clone())
    }

    fn write_partition(layout: &StorageLayout, day: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let path = layout.olap_domain_dir("logs").join(format!("dt={day}"));
        fs::create_dir(&path).unwrap();
        for (name, bytes) in files {
            fs::write(path.join(name), bytes).unwrap();
        }
        path
    }

    fn expected<'a>(name: &'a str, bytes: &[u8], protection: Protection) -> ExpectedFile<'a> {
        let mut hash = Sha256::new();
        hash.update(bytes);
        ExpectedFile {
            name,
            bytes: bytes.len() as u64,
            sha256: hash.finish(),
            protection,
        }
    }

    fn candidate<'a>(id: u64, day: &str, files: &'a [ExpectedFile<'a>]) -> ExpectedPartition<'a> {
        ExpectedPartition {
            id,
            domain: "logs",
            day: NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap(),
            priority: 10,
            files,
        }
    }

    fn pressure() -> Budget {
        Budget {
            used: 91,
            free: 8,
            quota: 100,
            low: 60,
            high: 90,
            pressure: false,
            audit: 5,
        }
    }

    #[test]
    fn preview_blocks_the_whole_mixed_or_partially_mapped_partition() {
        let (_root, layout) = owner();
        drop(acquire_maintenance_lock(&layout).unwrap());
        let mixed = write_partition(
            &layout,
            DAY_A,
            &[(FILE_A, b"ordinary"), (FILE_B, b"protected")],
        );
        let other = write_partition(&layout, DAY_B, &[(FILE_A, b"independent")]);
        let files_a = [
            expected(FILE_A, b"ordinary", Protection::Unprotected),
            expected(FILE_B, b"protected", Protection::Protected),
        ];
        let files_b = [expected(FILE_A, b"independent", Protection::Unprotected)];
        let first = candidate(1, DAY_A, &files_a);
        let second = candidate(2, DAY_B, &files_b);
        let review = preview_eviction(&layout, pressure(), &[first, second]).unwrap();
        assert_eq!(review.blocked, [(1, BlockReason::Protected)]);
        assert_eq!(
            review.decision,
            PreviewDecision::ConsiderEviction {
                id: 2,
                audit_bytes: 5
            }
        );

        let partial = candidate(1, DAY_A, &files_a[..1]);
        let review = preview_eviction(&layout, pressure(), &[partial]).unwrap();
        assert_eq!(review.blocked, [(1, BlockReason::IncompleteMapping)]);
        assert_eq!(review.decision, PreviewDecision::Backpressure);
        let mut active = files_a;
        active[1].protection = Protection::ActiveDependency;
        let review =
            preview_eviction(&layout, pressure(), &[candidate(1, DAY_A, &active)]).unwrap();
        assert_eq!(review.blocked, [(1, BlockReason::ActiveDependency)]);
        assert_eq!(review.decision, PreviewDecision::Backpressure);

        assert_eq!(fs::read(mixed.join(FILE_B)).unwrap(), b"protected");
        assert_eq!(fs::read(other.join(FILE_A)).unwrap(), b"independent");
    }

    #[test]
    fn preview_rejects_duplicate_identity_and_detects_same_length_content_change() {
        let (_root, layout) = owner();
        drop(acquire_maintenance_lock(&layout).unwrap());
        let path = write_partition(&layout, DAY_A, &[(FILE_A, b"actual")]);
        let wrong = [expected(FILE_A, b"forged", Protection::Unprotected)];
        let first = candidate(1, DAY_A, &wrong);
        let review = preview_eviction(&layout, pressure(), &[first]).unwrap();
        assert_eq!(review.blocked, [(1, BlockReason::ContentChanged)]);
        assert_eq!(review.decision, PreviewDecision::Backpressure);
        assert_eq!(
            preview_eviction(&layout, pressure(), &[first, candidate(1, DAY_B, &wrong)]),
            Err(PreviewError::DuplicatePartition)
        );
        assert_eq!(
            preview_eviction(&layout, pressure(), &[first, candidate(2, DAY_A, &wrong)]),
            Err(PreviewError::DuplicatePartition)
        );
        let alias = [wrong[0], wrong[0]];
        assert_eq!(
            preview_eviction(&layout, pressure(), &[candidate(1, DAY_A, &alias)]),
            Err(PreviewError::DuplicateFile)
        );

        let oversized = [ExpectedFile {
            bytes: MAX_HASH_BYTES + 1,
            ..wrong[0]
        }];
        assert_eq!(
            preview_eviction(&layout, pressure(), &[candidate(1, DAY_A, &oversized)]),
            Err(PreviewError::InputLimit)
        );
        assert_eq!(fs::read(path.join(FILE_A)).unwrap(), b"actual");
    }

    #[test]
    fn preview_requires_an_existing_lock_and_preserves_pending_state() {
        let (_root, layout) = owner();
        let lock_path = layout.state_dir().join(".olap-maintenance.lock");
        let marker = layout.state_dir().join(".uncommitted-partitions.json");
        let path = write_partition(&layout, DAY_A, &[(FILE_A, b"pending")]);
        let files = [expected(FILE_A, b"pending", Protection::Unprotected)];
        let first = candidate(1, DAY_A, &files);
        assert!(!lock_path.exists());
        assert!(matches!(
            preview_eviction(&layout, pressure(), &[first]),
            Err(PreviewError::SnapshotUnavailable(_))
        ));
        assert!(!lock_path.exists());
        let guard = acquire_maintenance_lock(&layout).unwrap();
        assert!(matches!(
            preview_eviction(&layout, pressure(), &[first]),
            Err(PreviewError::SnapshotUnavailable(_))
        ));
        assert!(!marker.exists());
        drop(guard);

        let state =
            format!(r#"[{{"domain":"logs","day":"{DAY_A}","files":[{{"name":"{FILE_A}"}}]}}]"#);
        fs::write(&marker, state.as_bytes()).unwrap();
        let result = preview_eviction(&layout, pressure(), &[first]).unwrap();
        assert_eq!(result.blocked, [(1, BlockReason::PendingPublication)]);
        assert_eq!(result.decision, PreviewDecision::Backpressure);
        assert_eq!(fs::read(&marker).unwrap(), state.as_bytes());
        assert_eq!(fs::read(path.join(FILE_A)).unwrap(), b"pending");
    }
}
