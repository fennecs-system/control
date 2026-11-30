//! The vault directory on disk: owner-only, opened under an advisory lock
//! (`flock` on `<vault>/.lock`). Readers share it; a writer holds it alone,
//! and only a writer's handle implements [`DirMut`], so the type system rules
//! out unlocked writes.
use std::fs::File;
use std::io::{Read, Write};
use std::marker::PhantomData;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{Dir, DirMut, Error};

/// A shared (read) lock.
pub struct Shared;
/// An exclusive (write) lock.
pub struct Exclusive;

/// The vault directory, held under a lock of kind `M` for the value's life.
pub struct FsDir<M> {
    path: PathBuf,
    _lock: File,
    mode: PhantomData<M>,
}

pub(crate) fn io(action: &'static str) -> impl Fn(std::io::Error) -> Error {
    move |error| Error::Io {
        action,
        kind: error.kind(),
    }
}

fn lock_file(path: &Path) -> Result<File, Error> {
    if !path.is_dir() {
        return Err(Error::NoVault);
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.join(".lock"))
        .map_err(io("open the vault lock"))
}

fn flock(file: &File, operation: libc::c_int) -> std::io::Result<()> {
    // SAFETY: flock on a descriptor this File owns.
    match unsafe { libc::flock(file.as_raw_fd(), operation) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

impl FsDir<Shared> {
    /// Waits for any writer to finish, then holds a shared lock.
    pub fn shared(path: &Path) -> Result<Self, Error> {
        let lock = lock_file(path)?;
        flock(&lock, libc::LOCK_SH).map_err(io("lock the vault for reading"))?;
        Ok(Self {
            path: path.to_owned(),
            _lock: lock,
            mode: PhantomData,
        })
    }
}

impl FsDir<Exclusive> {
    /// Takes the exclusive lock, retrying until `wait` has passed, then
    /// refuses with [`Error::Busy`] rather than hang behind a stuck writer.
    pub fn exclusive(path: &Path, wait: Duration) -> Result<Self, Error> {
        let lock = lock_file(path)?;
        let deadline = Instant::now() + wait;
        loop {
            match flock(&lock, libc::LOCK_EX | libc::LOCK_NB) {
                Ok(()) => {
                    return Ok(Self {
                        path: path.to_owned(),
                        _lock: lock,
                        mode: PhantomData,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Err(Error::Busy),
                Err(error) => {
                    return Err(Error::Io {
                        action: "lock the vault for writing",
                        kind: error.kind(),
                    });
                }
            }
        }
    }
}

/// Creates `path` (refusing an existing one) as an owner-only directory.
pub(crate) fn create_private_dir(path: &Path) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io("create the configuration directory"))?;
    }
    std::fs::create_dir(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => Error::AlreadyInitialized,
        kind => Error::Io {
            action: "create the vault directory",
            kind,
        },
    })?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(io("restrict the vault directory"))
}

/// Writes a new owner-only file durably; refuses an existing one or a symlink.
pub(crate) fn write_new(path: &Path, bytes: &[u8], mode: u32) -> Result<(), Error> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => Error::AlreadyInitialized,
            kind => Error::Io {
                action: "create a file",
                kind,
            },
        })?;
    file.write_all(bytes).map_err(io("write a file"))?;
    file.sync_all().map_err(io("sync a file"))
}

/// Replaces `path` atomically (temporary file, rename, directory sync).
pub(crate) fn replace(path: &Path, bytes: &[u8], mode: u32) -> Result<(), Error> {
    let parent = path.parent().ok_or(Error::Io {
        action: "find a parent directory",
        kind: std::io::ErrorKind::NotFound,
    })?;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    let temporary = PathBuf::from(temporary);
    remove(&temporary)?;
    write_new(&temporary, bytes, mode)?;
    std::fs::rename(&temporary, path).map_err(io("replace a file"))?;
    // The rename is durable only once the directory entry is synced.
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(io("sync a directory"))
}

/// Reads at most `limit` bytes, refusing symlinks; `None` if missing.
pub(crate) fn read(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, Error> {
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Io {
                action: "open a file",
                kind: error.kind(),
            });
        }
    };
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io("read a file"))?;
    (bytes.len() <= limit).then_some(Some(bytes)).ok_or(Error::Malformed)
}

pub(crate) fn remove(path: &Path) -> Result<(), Error> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(Error::Io {
            action: "remove a file",
            kind: error.kind(),
        }),
        _ => Ok(()),
    }
}

impl<M> Dir for FsDir<M> {
    fn read(&self, file: &str, limit: usize) -> Result<Option<Vec<u8>>, Error> {
        read(&self.path.join(file), limit)
    }
}

impl DirMut for FsDir<Exclusive> {
    fn create(&self, file: &str, bytes: &[u8]) -> Result<(), Error> {
        write_new(&self.path.join(file), bytes, 0o600)
    }

    fn replace(&self, file: &str, bytes: &[u8]) -> Result<(), Error> {
        replace(&self.path.join(file), bytes, 0o600)
    }

    fn remove(&self, file: &str) -> Result<(), Error> {
        remove(&self.path.join(file))
    }
}
