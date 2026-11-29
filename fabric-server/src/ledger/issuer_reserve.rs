//! Physically allocated raw-ingest capacity owned beside the canonical ledger.
//!
//! The caller must hold the canonical owner's exclusive lock and pass file
//! descriptors opened from that private state directory. The reserve is a
//! separate file because freeing SQLite pages does not free filesystem blocks.
//! This module deliberately does not mutate SQLite state: a missing reserve
//! after release is the durable fail-closed signal for issuer admission.

use rustix::{
    fd::AsFd,
    fs::{self, AtFlags, FallocateFlags, FileType, Mode, OFlags},
    io::Errno,
    process,
};
use std::{
    fmt,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::fd::{BorrowedFd, OwnedFd},
};

const FILE_NAME: &str = "issuer-raw.reserve";
const MAGIC: &[u8; 16] = b"FABRIC-RAW-RSV1\0";
const HEADER_BYTES: u64 = 40;
const MODE_PRIVATE: u32 = 0o600;

/// Durable identity stored by the SQLite owner when a reserve is provisioned.
/// The inode and generation prevent a replacement pathname from restoring
/// issuer eligibility after the original capacity was released.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Identity {
    pub device: u64,
    pub inode: u64,
    pub file_bytes: u64,
    pub capacity_bytes: u64,
    pub generation: [u8; 16],
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Io {
        operation: &'static str,
        errno: Errno,
    },
    Missing,
    Exists,
    Invalid(&'static str),
    InsufficientBeforeRelease {
        free_bytes: u64,
        allocated_bytes: u64,
        required_after_bytes: u64,
    },
    ReleasedButUncertain {
        operation: &'static str,
        errno: Option<Errno>,
        free_before_bytes: u64,
        free_after_bytes: Option<u64>,
    },
    ReleasedButInsufficient {
        released_bytes: u64,
        required_release_bytes: u64,
        free_after_bytes: u64,
        required_after_bytes: u64,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { operation, errno } => write!(f, "{operation}: {errno}"),
            Self::Missing => f.write_str("issuer raw reserve is missing"),
            Self::Exists => f.write_str("issuer raw reserve already exists"),
            Self::Invalid(reason) => write!(f, "invalid issuer raw reserve: {reason}"),
            Self::InsufficientBeforeRelease {
                free_bytes,
                allocated_bytes,
                required_after_bytes,
            } => write!(
                f,
                "reserve release cannot meet floor: free={free_bytes} allocated={allocated_bytes} required={required_after_bytes}"
            ),
            Self::ReleasedButUncertain {
                operation,
                errno,
                free_before_bytes,
                free_after_bytes,
            } => write!(
                f,
                "reserve was unlinked but release is uncertain during {operation}: errno={errno:?} free_before={free_before_bytes} free_after={free_after_bytes:?}"
            ),
            Self::ReleasedButInsufficient {
                released_bytes,
                required_release_bytes,
                free_after_bytes,
                required_after_bytes,
            } => write!(
                f,
                "reserve was released but observed capacity is insufficient: delta={released_bytes} required_delta={required_release_bytes} free_after={free_after_bytes} required_after={required_after_bytes}"
            ),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseEvidence {
    pub free_before_bytes: u64,
    pub free_after_bytes: u64,
    pub released_bytes: u64,
}

fn io(operation: &'static str, errno: Errno) -> Error {
    Error::Io { operation, errno }
}

pub(super) fn free_bytes(directory: BorrowedFd<'_>) -> Result<u64, Error> {
    let stats = fs::fstatvfs(directory).map_err(|errno| io("statvfs owner directory", errno))?;
    available_bytes(stats.f_bavail, stats.f_frsize, stats.f_bsize)
}

fn available_bytes(f_bavail: u64, f_frsize: u64, f_bsize: u64) -> Result<u64, Error> {
    let allocation_unit = if f_frsize != 0 { f_frsize } else { f_bsize };
    if allocation_unit == 0 {
        return Err(Error::Invalid("filesystem reports zero allocation unit"));
    }
    f_bavail
        .checked_mul(allocation_unit)
        .ok_or(Error::Invalid("filesystem available byte count overflow"))
}

fn stat(fd: impl AsFd, operation: &'static str) -> Result<fs::Stat, Error> {
    fs::fstat(fd).map_err(|errno| io(operation, errno))
}

fn mode(st_mode: u32) -> u32 {
    st_mode & 0o7777
}

fn validate_owner_directory(directory: BorrowedFd<'_>) -> Result<fs::Stat, Error> {
    let st = stat(directory, "stat owner directory")?;
    if FileType::from_raw_mode(st.st_mode as _) != FileType::Directory
        || st.st_uid != process::getuid().as_raw()
        || mode(st.st_mode) != 0o700
    {
        return Err(Error::Invalid(
            "owner directory must be owned and mode 0700",
        ));
    }
    Ok(st)
}

fn validate_database_device(database: BorrowedFd<'_>, owner_device: u64) -> Result<(), Error> {
    let st = stat(database, "stat canonical database")?;
    if FileType::from_raw_mode(st.st_mode as _) != FileType::RegularFile
        || st.st_uid != process::getuid().as_raw()
        || st.st_dev != owner_device
    {
        return Err(Error::Invalid(
            "canonical database and owner directory must be regular files on one device",
        ));
    }
    Ok(())
}

fn open_reserve(directory: BorrowedFd<'_>, write: bool) -> Result<OwnedFd, Error> {
    let mut flags = OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    flags |= if write { OFlags::RDWR } else { OFlags::RDONLY };
    match fs::openat(directory, FILE_NAME, flags, Mode::empty()) {
        Ok(fd) => Ok(fd),
        Err(Errno::NOENT) => Err(Error::Missing),
        Err(Errno::LOOP) => Err(Error::Invalid("reserve path is a symlink")),
        Err(errno) => Err(io("open reserve", errno)),
    }
}

fn validate_reserve_file(
    file: &mut File,
    owner_device: u64,
    identity: &Identity,
) -> Result<fs::Stat, Error> {
    let st = stat(&*file, "stat reserve")?;
    if FileType::from_raw_mode(st.st_mode as _) != FileType::RegularFile
        || st.st_uid != process::getuid().as_raw()
        || mode(st.st_mode) != MODE_PRIVATE
        || st.st_nlink != 1
        || st.st_dev != owner_device
        || st.st_dev != identity.device
        || st.st_ino != identity.inode
        || st.st_size < 0
        || st.st_size as u64 != identity.file_bytes
        || identity.file_bytes != identity.capacity_bytes.saturating_add(HEADER_BYTES)
        || st.st_blocks < 0
        || (st.st_blocks as u64).saturating_mul(512) < identity.file_bytes
    {
        return Err(Error::Invalid(
            "reserve owner, link count, identity, size, device, or allocation mismatch",
        ));
    }
    let mut header = [0u8; HEADER_BYTES as usize];
    file.seek(SeekFrom::Start(0)).map_err(|error| Error::Io {
        operation: "seek reserve header",
        errno: Errno::from_io_error(&error).unwrap_or(Errno::IO),
    })?;
    file.read_exact(&mut header).map_err(|error| Error::Io {
        operation: "read reserve header",
        errno: Errno::from_io_error(&error).unwrap_or(Errno::IO),
    })?;
    if &header[..MAGIC.len()] != MAGIC
        || header[MAGIC.len()..MAGIC.len() + 16] != identity.generation
        || u64::from_le_bytes(
            header[MAGIC.len() + 16..MAGIC.len() + 24]
                .try_into()
                .map_err(|_| Error::Invalid("reserve header length"))?,
        ) != identity.capacity_bytes
    {
        return Err(Error::Invalid("reserve header mismatch"));
    }
    Ok(st)
}

/// Physically reserve `capacity_bytes` by fallocating a sidecar in the owner's
/// directory. The caller must hold the owner's exclusive lock and persist the
/// returned identity before treating the issuer as enabled.
pub(crate) fn allocate(
    directory: BorrowedFd<'_>,
    database: BorrowedFd<'_>,
    capacity_bytes: u64,
    generation: [u8; 16],
    minimum_free_after_bytes: u64,
) -> Result<Identity, Error> {
    if capacity_bytes == 0 || generation == [0; 16] {
        return Err(Error::Invalid("capacity and generation must be nonzero"));
    }
    let owner = validate_owner_directory(directory)?;
    validate_database_device(database, owner.st_dev)?;
    let file_bytes = capacity_bytes
        .checked_add(HEADER_BYTES)
        .ok_or(Error::Invalid("reserve size overflow"))?;
    let free = free_bytes(directory)?;
    if free < file_bytes.saturating_add(minimum_free_after_bytes) {
        return Err(Error::InsufficientBeforeRelease {
            free_bytes: free,
            allocated_bytes: file_bytes,
            required_after_bytes: file_bytes.saturating_add(minimum_free_after_bytes),
        });
    }
    let fd = match fs::openat(
        directory,
        FILE_NAME,
        OFlags::RDWR
            | OFlags::CREATE
            | OFlags::EXCL
            | OFlags::NOFOLLOW
            | OFlags::CLOEXEC
            | OFlags::NONBLOCK,
        Mode::from_raw_mode(MODE_PRIVATE),
    ) {
        Ok(fd) => fd,
        Err(Errno::EXIST) => return Err(Error::Exists),
        Err(errno) => return Err(io("create reserve", errno)),
    };
    fs::fchmod(&fd, Mode::from_raw_mode(MODE_PRIVATE))
        .map_err(|errno| io("set reserve mode", errno))?;
    fs::fallocate(&fd, FallocateFlags::empty(), 0, file_bytes)
        .map_err(|errno| io("allocate reserve extents", errno))?;
    let mut file = File::from(fd);
    let mut header = [0u8; HEADER_BYTES as usize];
    header[..MAGIC.len()].copy_from_slice(MAGIC);
    header[MAGIC.len()..MAGIC.len() + 16].copy_from_slice(&generation);
    header[MAGIC.len() + 16..MAGIC.len() + 24].copy_from_slice(&capacity_bytes.to_le_bytes());
    file.write_all(&header).map_err(|error| Error::Io {
        operation: "write reserve header",
        errno: Errno::from_io_error(&error).unwrap_or(Errno::IO),
    })?;
    file.sync_all().map_err(|error| Error::Io {
        operation: "sync reserve file",
        errno: Errno::from_io_error(&error).unwrap_or(Errno::IO),
    })?;
    let st = validate_created_file(&file, owner.st_dev, file_bytes)?;
    fs::fsync(directory).map_err(|errno| io("sync owner directory", errno))?;
    let after = free_bytes(directory)?;
    if free.saturating_sub(after) < file_bytes || after < minimum_free_after_bytes {
        return Err(Error::Invalid(
            "reserve allocation was not physically observed",
        ));
    }
    Ok(Identity {
        device: st.st_dev,
        inode: st.st_ino,
        file_bytes,
        capacity_bytes,
        generation,
    })
}

fn validate_created_file(
    file: &File,
    owner_device: u64,
    file_bytes: u64,
) -> Result<fs::Stat, Error> {
    let st = stat(file, "stat created reserve")?;
    if FileType::from_raw_mode(st.st_mode as _) != FileType::RegularFile
        || st.st_uid != process::getuid().as_raw()
        || mode(st.st_mode) != MODE_PRIVATE
        || st.st_nlink != 1
        || st.st_dev != owner_device
        || st.st_size < 0
        || st.st_size as u64 != file_bytes
        || st.st_blocks < 0
        || (st.st_blocks as u64).saturating_mul(512) < file_bytes
    {
        return Err(Error::Invalid(
            "reserve allocation is not fully materialized",
        ));
    }
    Ok(st)
}

/// Verify that the expected reserve still names the original physically
/// allocated, private file. This check never creates or repairs the path, and
/// returns an open descriptor so callers can retain the inode while committing.
pub(crate) fn verify(
    directory: BorrowedFd<'_>,
    database: BorrowedFd<'_>,
    identity: &Identity,
) -> Result<File, Error> {
    let owner = validate_owner_directory(directory)?;
    validate_database_device(database, owner.st_dev)?;
    let fd = open_reserve(directory, false)?;
    let mut file = File::from(fd);
    validate_reserve_file(&mut file, owner.st_dev, identity)?;
    Ok(file)
}

/// Release the entire reserve file, before committing the raw transaction.
/// The caller must account for database growth, journal capacity, metadata,
/// and post-write floor in `required_after_bytes`; the `minimum_release_bytes`
/// check is only an observed filesystem delta, not a durability guarantee.
///
/// Once `unlinkat` succeeds, any later failure is reported as
/// `ReleasedButUncertain` or `ReleasedButInsufficient`, so the caller can keep
/// issuer writes disabled. The file descriptor is closed before `statvfs` to
/// ensure an unlinked ext4 inode has released its allocated blocks.
pub(crate) fn release_for_raw(
    directory: BorrowedFd<'_>,
    database: BorrowedFd<'_>,
    identity: &Identity,
    minimum_release_bytes: u64,
    required_after_bytes: u64,
) -> Result<ReleaseEvidence, Error> {
    let owner = validate_owner_directory(directory)?;
    validate_database_device(database, owner.st_dev)?;
    if minimum_release_bytes == 0 || minimum_release_bytes > identity.capacity_bytes {
        return Err(Error::Invalid("invalid release byte contract"));
    }
    let fd = open_reserve(directory, true)?;
    let mut file = File::from(fd);
    let before = validate_reserve_file(&mut file, owner.st_dev, identity)?;
    let free_before = free_bytes(directory)?;
    let allocated = (before.st_blocks as u64).saturating_mul(512);
    if free_before.saturating_add(allocated) < required_after_bytes {
        return Err(Error::InsufficientBeforeRelease {
            free_bytes: free_before,
            allocated_bytes: allocated,
            required_after_bytes,
        });
    }
    let path_stat = match fs::statat(directory, FILE_NAME, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::NOENT) => return Err(Error::Missing),
        Err(errno) => return Err(io("verify reserve path before unlink", errno)),
    };
    if path_stat.st_dev != before.st_dev || path_stat.st_ino != before.st_ino {
        return Err(Error::Invalid("reserve path changed before unlink"));
    }
    if let Err(errno) = fs::unlinkat(directory, FILE_NAME, AtFlags::empty()) {
        return Err(if errno == Errno::NOENT {
            Error::Missing
        } else {
            io("unlink reserve", errno)
        });
    }
    drop(file);
    if let Err(errno) = fs::fsync(directory) {
        return Err(Error::ReleasedButUncertain {
            operation: "sync owner directory after unlink",
            errno: Some(errno),
            free_before_bytes: free_before,
            free_after_bytes: None,
        });
    }
    match open_reserve(directory, false) {
        Err(Error::Missing) => {}
        Err(Error::Io { errno, .. }) => {
            return Err(Error::ReleasedButUncertain {
                operation: "verify reserve path absent after unlink",
                errno: Some(errno),
                free_before_bytes: free_before,
                free_after_bytes: None,
            });
        }
        Ok(fd) => {
            drop(fd);
            return Err(Error::ReleasedButUncertain {
                operation: "reserve path reappeared after unlink",
                errno: None,
                free_before_bytes: free_before,
                free_after_bytes: None,
            });
        }
        Err(_) => {
            return Err(Error::ReleasedButUncertain {
                operation: "reserve path is invalid after unlink",
                errno: None,
                free_before_bytes: free_before,
                free_after_bytes: None,
            });
        }
    }
    let free_after = free_bytes(directory).map_err(|_| Error::ReleasedButUncertain {
        operation: "measure filesystem after unlink",
        errno: None,
        free_before_bytes: free_before,
        free_after_bytes: None,
    })?;
    let released = free_after.saturating_sub(free_before);
    if released < minimum_release_bytes || free_after < required_after_bytes {
        return Err(Error::ReleasedButInsufficient {
            released_bytes: released,
            required_release_bytes: minimum_release_bytes,
            free_after_bytes: free_after,
            required_after_bytes,
        });
    }
    Ok(ReleaseEvidence {
        free_before_bytes: free_before,
        free_after_bytes: free_after,
        released_bytes: released,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self as stdfs, OpenOptions},
        os::fd::AsFd,
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
        path::Path,
    };

    fn root() -> tempfile::TempDir {
        let root = tempfile::Builder::new()
            .prefix("issuer-sidecar-unit-")
            .tempdir_in("/data/tmp")
            .expect("task-local test directory");
        stdfs::set_permissions(root.path(), stdfs::Permissions::from_mode(0o700)).unwrap();
        root
    }

    fn open_dir(path: &Path) -> File {
        File::open(path).unwrap()
    }

    fn database(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.join("canonical.sqlite"))
            .unwrap()
    }

    fn reserve_path(path: &Path) -> std::path::PathBuf {
        path.join(FILE_NAME)
    }

    #[test]
    fn available_bytes_uses_fragment_size_not_io_block_size() {
        assert_eq!(available_bytes(7, 1024, 4096), Ok(7 * 1024));
        assert_eq!(available_bytes(7, 0, 1024), Ok(7 * 1024));
        assert_eq!(
            available_bytes(1, 0, 0),
            Err(Error::Invalid("filesystem reports zero allocation unit"))
        );
        assert_eq!(
            available_bytes(u64::MAX, 2, 1),
            Err(Error::Invalid("filesystem available byte count overflow"))
        );
    }

    fn assert_private_bounded_mount(mount: &Path) {
        assert_eq!(mount, mount.canonicalize().expect("canonical mount"));
        let parent = mount.parent().expect("fixture parent");
        assert_eq!(parent.parent(), Some(Path::new("/data/tmp")));
        assert!(
            parent
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("issuer-fs-preflight."))
        );
        assert_eq!(
            mount.file_name().and_then(|name| name.to_str()),
            Some("mount")
        );
        let uid = rustix::process::getuid().as_raw();
        let parent_meta = stdfs::symlink_metadata(parent).expect("fixture parent metadata");
        assert!(
            parent_meta.is_dir()
                && !parent_meta.file_type().is_symlink()
                && parent_meta.uid() == uid
                && parent_meta.mode() & 0o077 == 0
        );
        let mount_meta = stdfs::symlink_metadata(mount).expect("mount metadata");
        assert!(mount_meta.is_dir() && !mount_meta.file_type().is_symlink());
        assert_eq!(mount_meta.uid(), uid);
        let image = parent.join("fs.img");
        let image_meta = stdfs::symlink_metadata(&image).expect("exact image");
        assert!(
            image_meta.is_file() && !image_meta.file_type().is_symlink() && image_meta.uid() == uid
        );
        assert_eq!(image_meta.len(), 64 * 1024 * 1024);
        assert!(image_meta.blocks().saturating_mul(512) >= image_meta.len());
        let mount_text = mount.to_str().expect("UTF-8 mount");
        let image_text = image.to_str().expect("UTF-8 image");
        assert!(
            !mount_text
                .chars()
                .any(|character| character.is_whitespace() || character == '\\')
                && !image_text
                    .chars()
                    .any(|character| character.is_whitespace() || character == '\\')
        );
        let mountinfo = stdfs::read_to_string("/proc/self/mountinfo").expect("mount identity");
        let exact = mountinfo
            .lines()
            .filter(|line| {
                let Some((left, right)) = line.split_once(" - ") else {
                    return false;
                };
                let path = left.split_whitespace().nth(4);
                let mut fields = right.split_whitespace();
                path == Some(mount_text)
                    && fields.next() == Some("fuse.ext4")
                    && fields.next() == Some(image_text)
            })
            .count();
        assert_eq!(exact, 1, "test must use the exact private ext4 image");
    }

    #[test]
    fn existing_entry_and_symlink_never_get_overwritten() {
        let root = root();
        let dir = open_dir(root.path());
        let db = database(root.path());
        let victim = root.path().join("victim");
        stdfs::write(&victim, b"preserve").unwrap();
        stdfs::write(reserve_path(root.path()), b"existing").unwrap();
        stdfs::set_permissions(
            reserve_path(root.path()),
            stdfs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(
            allocate(dir.as_fd(), db.as_fd(), 4096, [1; 16], 0),
            Err(Error::Exists)
        );
        assert_eq!(stdfs::read(reserve_path(root.path())).unwrap(), b"existing");

        stdfs::remove_file(reserve_path(root.path())).unwrap();
        symlink(&victim, reserve_path(root.path())).unwrap();
        assert_eq!(
            verify(
                dir.as_fd(),
                db.as_fd(),
                &Identity {
                    device: 0,
                    inode: 0,
                    file_bytes: HEADER_BYTES + 4096,
                    capacity_bytes: 4096,
                    generation: [1; 16],
                },
            )
            .unwrap_err(),
            Error::Invalid("reserve path is a symlink")
        );
        assert_eq!(stdfs::read(&victim).unwrap(), b"preserve");
    }

    #[test]
    fn hard_link_makes_an_allocated_reserve_unverifiable() {
        let root = root();
        let dir = open_dir(root.path());
        let db = database(root.path());
        let id = allocate(dir.as_fd(), db.as_fd(), 4096, [2; 16], 0).unwrap();
        stdfs::hard_link(reserve_path(root.path()), root.path().join("alias")).unwrap();
        assert_eq!(
            verify(dir.as_fd(), db.as_fd(), &id).unwrap_err(),
            Error::Invalid(
                "reserve owner, link count, identity, size, device, or allocation mismatch"
            )
        );
    }

    #[test]
    fn verified_reserve_descriptor_keeps_unlinked_inode_open() {
        let root = root();
        let dir = open_dir(root.path());
        let db = database(root.path());
        let id = allocate(dir.as_fd(), db.as_fd(), 4096, [4; 16], 0).unwrap();
        let verified = verify(dir.as_fd(), db.as_fd(), &id).unwrap();
        let before = fs::fstat(&verified).unwrap();
        assert_eq!(before.st_ino, id.inode);
        fs::unlinkat(dir.as_fd(), FILE_NAME, AtFlags::empty()).unwrap();
        let after = fs::fstat(&verified).unwrap();
        assert_eq!(after.st_ino, id.inode);
        assert_eq!(after.st_nlink, 0);
        assert!(after.st_blocks >= before.st_blocks);
        assert_eq!(after.st_size, before.st_size);
    }

    #[test]
    #[ignore = "requires guarded private ext4/FUSE capacity filesystem"]
    fn allocated_reserve_release_is_observed_after_closing_inode() {
        let mount = std::env::var_os("FABRIC_ISSUER_BOUNDED_MOUNT")
            .map(std::path::PathBuf::from)
            .expect("explicit bounded filesystem mount");
        assert_private_bounded_mount(&mount);
        let root = tempfile::Builder::new()
            .prefix("issuer-sidecar-capacity-")
            .tempdir_in(&mount)
            .unwrap();
        stdfs::set_permissions(root.path(), stdfs::Permissions::from_mode(0o700)).unwrap();
        let dir = open_dir(root.path());
        let db = database(root.path());
        let id = allocate(dir.as_fd(), db.as_fd(), 512 * 1024, [3; 16], 64 * 1024).unwrap();
        verify(dir.as_fd(), db.as_fd(), &id).unwrap();
        let filler_path = root.path().join("filler.bin");
        let mut filler = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&filler_path)
            .unwrap();
        let initial_free = free_bytes(dir.as_fd()).unwrap();
        let stats = fs::fstatvfs(dir.as_fd()).unwrap();
        let block_size = if stats.f_frsize != 0 {
            stats.f_frsize
        } else {
            stats.f_bsize
        };
        assert!(block_size > 0);
        let target_free = 32 * 1024;
        let required_floor = 64 * 1024;
        println!(
            "reserve_fill_start initial_free={initial_free} target_free={target_free} floor={required_floor}"
        );
        let mut offset = 0u64;
        let mut operations = 0u64;
        let mut enospc_seen = false;
        while operations < 32 {
            let free_now = free_bytes(dir.as_fd()).unwrap();
            if free_now < target_free {
                break;
            }
            let available = free_now.saturating_sub(target_free);
            let request = (available.min(4 * 1024 * 1024) / block_size) * block_size;
            if request == 0 {
                break;
            }
            match fs::fallocate(&filler, FallocateFlags::empty(), offset, request) {
                Ok(()) => {
                    offset = offset.saturating_add(request);
                    operations += 1;
                    let after = free_bytes(dir.as_fd()).unwrap();
                    let allocated = filler.metadata().unwrap().blocks().saturating_mul(512);
                    assert!(allocated >= offset, "fallocate extent was not materialized");
                    assert!(
                        after < free_now,
                        "statvfs did not observe filler allocation"
                    );
                    println!(
                        "reserve_fill_extent operation={operations} requested={request} allocated={allocated} free_after={after}"
                    );
                }
                Err(errno) if errno == Errno::NOSPC => {
                    enospc_seen = true;
                    println!(
                        "reserve_fill_enospc operation={} requested={} free={free_now}",
                        operations + 1,
                        request
                    );
                    break;
                }
                Err(errno) => panic!("fallocate filler failed unexpectedly: {errno}"),
            }
        }
        if !enospc_seen {
            filler.seek(SeekFrom::End(0)).unwrap();
            let witness = [0x5a; 64 * 1024];
            match filler.write(&witness) {
                Ok(count) => println!("reserve_fill_write_witness=allocated count={count}"),
                Err(error) if error.raw_os_error() == Some(28) => {
                    enospc_seen = true;
                    println!("reserve_fill_write_witness=enospc");
                }
                Err(error) => panic!("write witness failed unexpectedly: {error}"),
            }
            filler.sync_all().unwrap_or_else(|error| {
                assert_eq!(
                    error.raw_os_error(),
                    Some(28),
                    "only ENOSPC is expected while syncing the witness"
                );
            });
            assert!(filler.metadata().unwrap().blocks() > 0);
        }
        let free_before = free_bytes(dir.as_fd()).unwrap();
        assert!(
            free_before < required_floor,
            "real statvfs free bytes did not cross the declared floor: {free_before}"
        );
        println!(
            "reserve_fill_complete operations={operations} allocated={offset} free_before_release={free_before} enospc_seen={enospc_seen}"
        );
        drop(filler);
        let evidence =
            release_for_raw(dir.as_fd(), db.as_fd(), &id, 512 * 1024, required_floor).unwrap();
        println!(
            "reserve_release_evidence free_before={} free_after={} observed_credit={}",
            evidence.free_before_bytes, evidence.free_after_bytes, evidence.released_bytes
        );
        assert!(evidence.released_bytes >= 512 * 1024);
        assert!(evidence.free_after_bytes >= required_floor);
        assert!(evidence.free_after_bytes > free_before);
        assert!(matches!(
            verify(dir.as_fd(), db.as_fd(), &id),
            Err(Error::Missing)
        ));
    }

    #[test]
    #[ignore = "requires guarded private ext4/FUSE capacity filesystem"]
    fn staged_canonical_batch_can_spend_reserved_capacity_and_survive_restart() {
        use crate::{issuer_config::IssuerProvision, ledger::Ledger};
        use fabric::{
            canonical::{ForwardRecord, MAX_BATCH_BYTES},
            observation::{self, Data, Identity, ObservationV3},
        };

        let mount = std::env::var_os("FABRIC_ISSUER_BOUNDED_MOUNT")
            .map(std::path::PathBuf::from)
            .expect("explicit bounded filesystem mount");
        assert_private_bounded_mount(&mount);
        let root = tempfile::Builder::new()
            .prefix("issuer-raw-commit-")
            .tempdir_in(&mount)
            .unwrap();
        let ledger_path = root.path().join("ledger");
        let quota = 32 * 1024 * 1024;
        let provision = IssuerProvision {
            restore_epoch: 1,
            policy_sha256: [7; 32],
            physical_reserve_bytes: 512 * 1024,
            aggregate_bytes: 1024 * 1024,
            scopes: Vec::new(),
            rosters: Vec::new(),
        };
        let mut ledger = Ledger::open(&ledger_path, quota).unwrap();
        ledger.provision_issuer(&provision, &[]).unwrap();
        let reserve_path = reserve_path(&ledger_path);
        let reserve_metadata = stdfs::metadata(&reserve_path).unwrap();
        assert!(reserve_metadata.blocks() * 512 >= provision.physical_reserve_bytes);
        let batch = |start| -> Vec<ForwardRecord> {
            (start..start + 8)
                .map(|source_id| {
                    let raw = serde_json::to_string(&ObservationV3 {
                        version: observation::VERSION_V3,
                        registry: observation::REGISTRY_V3.into(),
                        context: fabric::run::RunContext {
                            run_id: "aaaa0000-0000-0000-0000-000000000001".into(),
                        },
                        identity: Identity {
                            producer: "raw-pressure".into(),
                            generation: "fixture".into(),
                            sequence: source_id,
                        },
                        timestamp_ns: source_id,
                        resource: "local".into(),
                        data: Data::JsonLog {
                            fields: [("payload".into(), "x".repeat(32_000).into())]
                                .into_iter()
                                .collect(),
                        },
                    })
                    .unwrap();
                    ForwardRecord { source_id, raw }
                })
                .collect()
        };
        let first = batch(1);
        let pending = batch(9);
        let bytes: usize = pending.iter().map(|record| record.raw.len()).sum();
        assert!((MAX_BATCH_BYTES - 8192..=MAX_BATCH_BYTES).contains(&bytes));
        assert_eq!(ledger.ingest("raw-pressure", &first).unwrap(), 8);
        assert!(reserve_path.is_file());

        let directory = open_dir(root.path());
        let filler = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.path().join("filler.bin"))
            .unwrap();
        let stats = fs::fstatvfs(&directory).unwrap();
        let block = stats.f_frsize.max(1);
        let mut offset = 0;
        for _ in 0..17 {
            let available = free_bytes(directory.as_fd()).unwrap();
            let length = available.saturating_sub(160 * 1024).min(4 * 1024 * 1024) / block * block;
            if length == 0 {
                break;
            }
            assert!(offset + length <= 64 * 1024 * 1024);
            fs::fallocate(&filler, FallocateFlags::empty(), offset, length).unwrap();
            offset += length;
        }
        filler.sync_all().unwrap();
        assert!(offset > 0 && filler.metadata().unwrap().blocks() * 512 >= offset);
        drop(filler);
        let before = free_bytes(directory.as_fd()).unwrap();
        assert!((64 * 1024..=192 * 1024).contains(&before));
        assert_eq!(ledger.ingest("raw-pressure", &first).unwrap(), 8);
        assert!(ledger.ingest("raw-pressure", &pending[1..]).is_err());
        assert_eq!(ledger.frontiers().unwrap()["raw-pressure"], 8);
        assert!(reserve_path.is_file());
        assert_eq!(ledger.ingest("raw-pressure", &pending).unwrap(), 16);
        assert!(!reserve_path.exists());
        let after = free_bytes(directory.as_fd()).unwrap();
        assert!(after > before);
        println!("raw_commit bytes={bytes} free_before={before} free_after={after}");

        drop(ledger);
        let mut reopened = Ledger::open(&ledger_path, quota).unwrap();
        reopened.provision_issuer(&provision, &[]).unwrap();
        assert!(!reserve_path.exists());
        assert_eq!(reopened.frontiers().unwrap()["raw-pressure"], 16);
        assert_eq!(reopened.ingest("raw-pressure", &pending).unwrap(), 16);
        let recovered = reopened.read("raw-pressure", 8, 16, 8).unwrap();
        assert_eq!(recovered.len(), pending.len());
        for (retained, source) in recovered.iter().zip(pending) {
            assert_eq!(retained.source_id, source.source_id);
            assert_eq!(retained.raw, source.raw);
        }
    }
}
