use super::*;
use crate::restored_evidence::{Manifest, Profile};
use fabric_core::MetricPoint;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use tempfile::TempDir;

const CHILD: &str = "retention_eviction::tests::fixture_child";
const SOURCE_VOLUME: &str = "FABRIC_TEST_RETENTION_SOURCE_VOLUME";
const ARCHIVE_VOLUME: &str = "FABRIC_TEST_RETENTION_ARCHIVE_VOLUME";

fn digest(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(bytes);
    hash.finish()
}

struct Fixture {
    source: TempDir,
    control: TempDir,
    archive: TempDir,
    source_file: PathBuf,
    archive_file: PathBuf,
    original: Vec<u8>,
    mapping: Mapping,
}

impl Fixture {
    fn new() -> Self {
        let volume = |name| {
            let root = PathBuf::from(std::env::var_os(name).expect("set disposable volume root"));
            let dir = open_private_dir(&root).expect("private fixture volume root");
            drop(dir);
            tempfile::Builder::new()
                .prefix("retention-fixture-")
                .tempdir_in(root)
                .unwrap()
        };
        let source = volume(SOURCE_VOLUME);
        let archive = volume(ARCHIVE_VOLUME);
        let control = tempfile::Builder::new()
            .prefix("audit-fixture-")
            .tempdir_in("/data/tmp")
            .unwrap();
        for directory in [source.path(), archive.path(), control.path()] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir(control.path().join("scratch")).unwrap();
        for owner in [control.path(), archive.path()] {
            fs::write(owner.join("owner.lock"), []).unwrap();
        }
        let roots = Roots::open(source.path(), control.path(), archive.path()).unwrap();
        let (_control, _archive) = roots.lock().unwrap();

        let day = NaiveDate::from_ymd_opt(2026, 1, 22).unwrap();
        let timestamp_ms = day
            .and_hms_opt(1, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        let catalog = crate::CatalogStore::open(source.path()).unwrap();
        let olap = crate::OlapParquetStore::new(catalog.layout().clone());
        let file = olap
            .write_metrics(&[MetricPoint {
                timestamp_ms,
                name: "synthetic.retention.cpu".into(),
                value: 4.0,
                host: "fixture".into(),
                unit: "fixture.service".into(),
                slice: "fixture.slice".into(),
                pid: None,
                labels_json: "{}".into(),
            }])
            .unwrap()
            .pop()
            .unwrap();
        let original = fs::read(&file).unwrap();
        let source_identity = |path: &Path| Identity::from(&fs::symlink_metadata(path).unwrap());
        let manifest = Manifest {
            version: 1,
            authority: "fixture-archive".into(),
            origin: "generated-retention".into(),
            candidate_id: 17,
            profile: Profile::Exact,
            artifact_len: original.len() as u64,
            artifact_digest: digest(&original),
        };
        let manifest_json = serde_json::to_vec(&manifest).unwrap();
        let object = publish_archive(&roots.archive, &manifest_json, &original);
        let mapping = Mapping {
            generation: 21,
            held: Some(false),
            binding: Some(Binding {
                operation: 11,
                candidate: manifest.candidate_id,
                source: source_identity(source.path()),
                origin: manifest.origin,
                domain: "metrics".into(),
                day: day.to_string(),
                partition: source_identity(file.parent().unwrap()),
                name: file.file_name().unwrap().to_str().unwrap().to_owned(),
                file: source_identity(&file),
                bytes: manifest.artifact_len,
                artifact_digest: manifest.artifact_digest,
                authority: manifest.authority,
                archive: source_identity(archive.path()),
                version: "retained-v1".into(),
                object,
                manifest_digest: digest(&manifest_json),
            }),
        };
        write_record(
            &roots.control,
            MAPPING,
            &mapping,
            RenameFlags::NOREPLACE,
            Refusal::Authority,
        )
        .unwrap();
        Self {
            source,
            control,
            archive_file: archive.path().join("retained-v1/artifact.parquet"),
            archive,
            source_file: file,
            original,
            mapping,
        }
    }

    fn roots(&self) -> Roots {
        Roots::open(self.source.path(), self.control.path(), self.archive.path()).unwrap()
    }

    fn execute(&self) -> Result<Audit, Refusal> {
        self.roots().evict(|_| {})
    }

    fn set_mapping(&self, mapping: &Mapping) {
        let roots = self.roots();
        let (_control, _archive) = roots.lock().unwrap();
        replace_mapping(&roots.control, mapping);
    }

    fn worker(&self, action: &str) -> ExitStatus {
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", CHILD, "--nocapture"])
            .env("FABRIC_RETENTION_CHILD_ACTION", action)
            .env("FABRIC_RETENTION_CHILD_SOURCE", self.source.path())
            .env("FABRIC_RETENTION_CHILD_CONTROL", self.control.path())
            .env("FABRIC_RETENTION_CHILD_ARCHIVE", self.archive.path())
            .status()
            .unwrap()
    }

    fn restore(&self) {
        assert!(self.worker("restore").success());
        self.assert_restored(self.mapping.generation);
    }

    fn assert_restored(&self, generation: u64) {
        let restored: Restored = read_record(&self.roots().control, RESTORE, Refusal::Restore)
            .unwrap()
            .unwrap();
        assert_eq!(restored.generation, generation);
        let binding = self.mapping.binding.as_ref().unwrap();
        assert_eq!(&restored.binding, binding);
        let mut files = fs::read_dir(self.control.path().join("scratch")).unwrap();
        let restored_file = files.next().unwrap().unwrap().path();
        assert_exact_private_file(
            &restored_file,
            &self.original,
            binding.artifact_digest,
            0o600,
        );
        assert!(files.next().is_none());
    }

    fn assert_source(&self) {
        assert_eq!(fs::read(&self.source_file).unwrap(), self.original);
        assert!(!self.control.path().join(AUDIT).exists());
    }

    fn assert_committed(&self, expected: &Audit) {
        assert!(!self.source_file.exists());
        let audit: Audit = read_record(&self.roots().control, AUDIT, Refusal::Pending)
            .unwrap()
            .unwrap();
        assert_eq!(&audit, expected);
        let Data::Gap { source, reason } = audit.gap else {
            panic!("expected structured gap");
        };
        assert_eq!(source, "generated-retention");
        assert!(reason.contains("operation 11"));
        assert!(!self.control.path().join(INTENT).exists());
        assert_eq!(fs::read(&self.archive_file).unwrap(), self.original);
    }
}

fn assert_exact_private_file(path: &Path, original: &[u8], expected_digest: [u8; 32], mode: u32) {
    let meta = fs::symlink_metadata(path).unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.uid(), rustix::process::getuid().as_raw());
    assert_eq!(meta.mode() & 0o777, mode);
    assert_eq!(meta.nlink(), 1);
    let bytes = fs::read(path).unwrap();
    assert_eq!(bytes, original);
    assert_eq!(digest(&bytes), expected_digest);
}

fn replace_mapping(control: &File, mapping: &Mapping) {
    let prior: Mapping = read_record(control, MAPPING, Refusal::Authority)
        .unwrap()
        .unwrap();
    assert!(mapping.generation > prior.generation);

    write_record(
        control,
        MAPPING,
        mapping,
        RenameFlags::empty(),
        Refusal::Authority,
    )
    .unwrap();
}

fn publish_archive(archive: &File, manifest: &[u8], artifact: &[u8]) -> Identity {
    // The archive owner holds its exclusive lock through object creation.
    // The controller publishes its mapping only after the directory is durable.
    rustix::fs::mkdirat(archive, "retained-v1", Mode::RWXU).unwrap();
    let object = open_child_dir_nofollow(archive, "retained-v1", "archive version")
        .unwrap()
        .unwrap();
    for (name, bytes) in [("manifest.json", manifest), ("artifact.parquet", artifact)] {
        let mut file = File::from(
            openat(
                &object,
                name,
                OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .unwrap(),
        );
        file.write_all(bytes).unwrap();
        rustix::fs::fchmod(&file, Mode::RUSR).unwrap();
        file.sync_all().unwrap();
    }
    object.sync_all().unwrap();
    archive.sync_all().unwrap();
    identity(&object, Refusal::Archive).unwrap()
}

#[test]
#[ignore = "requires a controller-owned disposable retention fixture"]
fn fixture_child() {
    let Some(action) = std::env::var_os("FABRIC_RETENTION_CHILD_ACTION") else {
        panic!("missing fixture child action");
    };
    let path = |name| PathBuf::from(std::env::var_os(name).expect("missing fixture root"));
    let roots = Roots::open(
        &path("FABRIC_RETENTION_CHILD_SOURCE"),
        &path("FABRIC_RETENTION_CHILD_CONTROL"),
        &path("FABRIC_RETENTION_CHILD_ARCHIVE"),
    )
    .unwrap();
    match action.to_str().unwrap() {
        "restore" => roots.restore().unwrap(),
        "recover" => {
            roots.evict(|_| {}).unwrap();
        }
        action @ ("kill-before-unlink" | "kill-after-unlink" | "kill-before-audit") => {
            let target = match action {
                "kill-before-unlink" => Stage::BeforeUnlink,
                "kill-after-unlink" => Stage::AfterUnlink,
                _ => Stage::BeforeAudit,
            };
            let result = roots.evict(|stage| {
                if stage == target {
                    rustix::process::kill_process(
                        rustix::process::getpid(),
                        rustix::process::Signal::KILL,
                    )
                    .unwrap();
                }
            });
            panic!("crash point did not kill the child: {result:?}");
        }
        _ => panic!("unrecognized fixture child action"),
    }
}

#[test]
#[ignore = "requires distinct disposable source and archive volumes"]
fn protected_eviction_exact_restore_and_idempotent_gap() {
    let fixture = Fixture::new();
    for shared_volume in [
        fixture.source.path().parent(),
        fixture.archive.path().parent(),
    ] {
        let other_control = tempfile::Builder::new()
            .prefix("aliased-control-")
            .tempdir_in(shared_volume.unwrap())
            .unwrap();
        fs::set_permissions(other_control.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(
            Roots::open(
                fixture.source.path(),
                other_control.path(),
                fixture.archive.path()
            ),
            Err(Refusal::Fixture),
        ));
    }
    assert_eq!(fixture.execute(), Err(Refusal::Restore));
    fixture.assert_source();
    fixture.restore();
    assert_eq!(
        rustix::fs::mkdirat(&fixture.roots().archive, "retained-v1", Mode::RWXU),
        Err(rustix::io::Errno::EXIST),
    );
    let audit = fixture.execute().unwrap();
    fixture.assert_committed(&audit);
    assert_eq!(fixture.execute(), Ok(audit));
}

#[test]
#[ignore = "requires distinct disposable source and archive volumes"]
fn hold_mapping_archive_and_audit_refusals_preserve_the_source() {
    let fixture = Fixture::new();
    fixture.restore();
    let mut mapping = fixture.mapping.clone();
    mapping.generation += 1;
    mapping.binding = None;
    fixture.set_mapping(&mapping);
    assert_eq!(fixture.execute(), Err(Refusal::Mapping));
    fixture.assert_source();
    mapping.generation += 1;
    mapping.binding = fixture.mapping.binding.clone();
    mapping.held = None;
    fixture.set_mapping(&mapping);
    assert_eq!(fixture.execute(), Err(Refusal::Hold));

    let roots = fixture.roots();
    let controller = exclusive(&roots.control, "owner.lock", Refusal::Authority).unwrap();
    mapping.generation += 1;
    mapping.held = Some(true);
    replace_mapping(&roots.control, &mapping);
    assert_eq!(fixture.execute(), Err(Refusal::Authority));
    drop(controller);
    assert_eq!(fixture.execute(), Err(Refusal::Hold));
    fixture.assert_source();

    mapping.generation += 1;
    mapping.held = Some(false);
    fixture.set_mapping(&mapping);
    assert_eq!(fixture.execute(), Err(Refusal::Restore));
    assert!(fixture.worker("restore").success());
    fixture.assert_restored(mapping.generation);
    let archive_gate = exclusive(&roots.archive, "owner.lock", Refusal::Archive).unwrap();
    assert_eq!(fixture.execute(), Err(Refusal::Archive));
    drop(archive_gate);
    let side = fixture.source_file.with_file_name("part-extra.parquet");
    fs::write(&side, b"unmapped fixture evidence").unwrap();
    assert_eq!(fixture.execute(), Err(Refusal::Mapping));
    fixture.assert_source();
    fs::remove_file(side).unwrap();

    // Exercise owner-side faults only in the disposable archive. Rootless
    // ext4 rejects renaming a read-only inode even in a writable owner
    // directory. Enable owner write only while altering the fixture.
    let archive_owner = || exclusive(&roots.archive, "owner.lock", Refusal::Archive).unwrap();
    let owner = archive_owner();
    let object = open_child_dir_nofollow(&roots.archive, "retained-v1", "fixture archive version")
        .unwrap()
        .unwrap();
    let object_meta = object.metadata().unwrap();
    assert_eq!(object_meta.uid(), rustix::process::getuid().as_raw());
    assert_eq!(object_meta.mode() & 0o777, 0o700);
    let expected_digest = mapping.binding.as_ref().unwrap().artifact_digest;
    assert_exact_private_file(
        &fixture.archive_file,
        &fixture.original,
        expected_digest,
        0o400,
    );
    let artifact = open_file(&object, "artifact.parquet", Refusal::Archive).unwrap();
    let allow_write = || rustix::fs::fchmod(&artifact, Mode::RUSR | Mode::WUSR).unwrap();
    let seal = || {
        rustix::fs::fchmod(&artifact, Mode::RUSR).unwrap();
        artifact.sync_all().unwrap();
        object.sync_all().unwrap();
    };
    allow_write();
    rustix::fs::renameat(&object, "artifact.parquet", &object, "artifact.hidden").unwrap();
    drop(owner);
    assert_eq!(fixture.execute(), Err(Refusal::Archive));
    fixture.assert_source();

    let owner = archive_owner();
    rustix::fs::renameat(&object, "artifact.hidden", &object, "artifact.parquet").unwrap();
    fs::write(&fixture.archive_file, vec![0; fixture.original.len()]).unwrap();
    seal();
    drop(owner);
    assert_eq!(fixture.execute(), Err(Refusal::Archive));
    fixture.assert_source();

    let owner = archive_owner();
    allow_write();
    fs::write(&fixture.archive_file, &fixture.original).unwrap();
    seal();
    assert_exact_private_file(
        &fixture.archive_file,
        &fixture.original,
        expected_digest,
        0o400,
    );
    fixture.assert_restored(mapping.generation);
    drop(owner);

    fs::create_dir(fixture.control.path().join(".new-record")).unwrap();
    assert_eq!(fixture.execute(), Err(Refusal::Reserve));
    fixture.assert_source();
    assert!(!fixture.control.path().join(INTENT).exists());
}

#[test]
#[ignore = "requires distinct disposable source and archive volumes"]
fn changed_inode_bytes_and_unconfirmed_source_prevent_unlink() {
    let fixture = Fixture::new();
    fixture.restore();
    let binding = fixture.mapping.binding.as_ref().unwrap();
    let pending = std::collections::BTreeSet::from([(
        binding.domain.as_str(),
        binding.partition_day().unwrap(),
    )]);
    crate::save_uncommitted_partitions(&fixture.roots().layout, &pending).unwrap();
    assert_eq!(fixture.execute(), Err(Refusal::PendingPublication));
    fixture.assert_source();
    crate::save_uncommitted_partitions(&fixture.roots().layout, &Default::default()).unwrap();
    fs::write(&fixture.source_file, vec![0; fixture.original.len()]).unwrap();
    assert_eq!(fixture.execute(), Err(Refusal::SourceChanged));
    fs::write(&fixture.source_file, &fixture.original).unwrap();

    let original = fixture.source.path().join("original.parquet");
    fs::rename(&fixture.source_file, &original).unwrap();
    fs::write(&fixture.source_file, &fixture.original).unwrap();
    assert_eq!(fixture.execute(), Err(Refusal::SourceChanged));
    fixture.assert_source();
    assert!(!fixture.control.path().join(INTENT).exists());
}

#[test]
#[ignore = "requires distinct disposable source and archive volumes"]
fn process_death_before_and_after_unlink_recovers_without_duplicate_audit() {
    for (action, source_remains) in [
        ("kill-before-unlink", true),
        ("kill-after-unlink", false),
        ("kill-before-audit", false),
    ] {
        let fixture = Fixture::new();
        fixture.restore();
        assert_eq!(fixture.worker(action).signal(), Some(9));
        assert_eq!(fixture.source_file.exists(), source_remains);
        assert!(fixture.control.path().join(INTENT).is_file());
        assert!(!fixture.control.path().join(AUDIT).exists());

        let mut mapping = fixture.mapping.clone();
        mapping.generation += 1;
        mapping.held = Some(true);
        fixture.set_mapping(&mapping);
        if source_remains {
            assert_eq!(fixture.execute(), Err(Refusal::Hold));
            fixture.assert_source();
            mapping.generation += 1;
            mapping.held = Some(false);
            fixture.set_mapping(&mapping);
            assert_eq!(fixture.execute(), Err(Refusal::Restore));
            fixture.assert_source();
            assert!(fixture.worker("restore").success());
            fixture.assert_restored(mapping.generation);
        }
        assert!(fixture.worker("recover").success());
        let audit = fixture.execute().unwrap();
        fixture.assert_committed(&audit);
        assert_eq!(
            audit.restored.generation,
            if source_remains {
                mapping.generation
            } else {
                fixture.mapping.generation
            },
        );
    }
}
