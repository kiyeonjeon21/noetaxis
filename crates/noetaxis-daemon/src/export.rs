//! Portable exports of a state directory, and their restore into a new one.
//!
//! # Layout
//!
//! An export is a directory that holds two things and nothing else:
//!
//! - [`DATABASE_FILE`], a consistent copy of the store written by
//!   [`Store::backup`];
//! - [`ARTIFACTS_DIR`](artifact::ARTIFACTS_DIR), with the file of every
//!   artifact that copy records, under the name the record gives it.
//!
//! The directory is created with mode 0700 and every file with mode 0600,
//! each file and directory synced.
//! No secret of the secret backend, no local token, no listen address, no
//! lock, no graph file and no terminal's screen file is part of it, and the
//! store holds no credential, so an export holds none.
//! A terminal of the export is restored with its record and events only, so
//! its snapshot answers `terminal_screen_unavailable`.
//!
//! # Export
//!
//! [`export`] needs no daemon lock, like a backup, so it runs beside a
//! daemon that keeps committing.
//! It copies the store first, then reads the copy read-only
//! ([`Store::recorded_artifacts`]) and copies each recorded artifact file
//! from the live artifact directory.
//! An artifact file never changes once it is recorded, and a deletion
//! removes the record before the file, so the only way a recorded file is
//! missing is that the daemon deleted its artifact after the copy of the
//! store: the export then discards what it wrote and starts again from a new
//! copy of the store, at most [`EXPORT_ATTEMPTS`] times in all, and then
//! fails with [`ExportError::Unsettled`].
//! An export that fails leaves no partial export: it removes what it wrote,
//! and the destination too when it created it.
//!
//! # Restore
//!
//! [`restore`] fills a new state directory, which must not exist or be
//! empty, from an export: it holds the lock of the state directory while it
//! works, checks that the export's store is a store and that every artifact
//! it records has a file of the recorded size whose Arrow IPC footer reads,
//! copies the store and those files with owner-only modes, syncs them, and
//! opens the restored store with [`Store::open`].
//! A restore that fails leaves the state directory as it found it.
//! A daemon started on the restored state directory then records every
//! query the export holds queued or running as interrupted.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::artifact::{self, ArtifactDir, ArtifactError};
use crate::state_dir::{self, DIR_MODE, FILE_MODE, StateDirError, StateDirLock};
use crate::store::{Artifact, DATABASE_FILE, Store, StoreError};

/// How many times [`export`] copies the store before it gives up on a
/// daemon that keeps deleting artifacts while their files are copied.
pub const EXPORT_ATTEMPTS: u32 = 5;

/// Everything that can go wrong with an export or a restore.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The destination of an export, or the state directory of a restore,
    /// exists and is not an empty directory.
    #[error("{} must not exist or be an empty directory", path.display())]
    NotEmpty {
        /// The path at fault.
        path: PathBuf,
    },

    /// The store could not be copied, read or opened.
    #[error(transparent)]
    Store(#[from] StoreError),

    /// The lock or the mode of a file or directory could not be set.
    #[error(transparent)]
    StateDir(#[from] StateDirError),

    /// An artifact path or file is not valid.
    #[error(transparent)]
    Artifact(#[from] ArtifactError),

    /// A file or directory could not be created, read, written, synced or
    /// removed.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file or directory at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },

    /// The running daemon deleted an artifact during every attempt.
    #[error(
        "the running daemon deleted an artifact while its file was copied, in each of \
         {attempts} attempts; nothing was exported"
    )]
    Unsettled {
        /// How many attempts were made.
        attempts: u32,
    },

    /// An artifact the export records has no file in it.
    #[error("artifact {id} records the file {path}, which the export does not hold")]
    MissingArtifact {
        /// The artifact.
        id: String,
        /// The recorded path, relative to the export.
        path: String,
    },

    /// An artifact file whose size is not the recorded one.
    #[error("artifact {id}: the file {} holds {found} bytes, its record {recorded}", path.display())]
    SizeMismatch {
        /// The artifact.
        id: String,
        /// The file at fault.
        path: PathBuf,
        /// The size of the file.
        found: u64,
        /// The size the record gives.
        recorded: u64,
    },

    /// A failure, after which what was written could not all be removed.
    #[error("{cause}; and the partial copy at {} could not be removed: {source}", path.display())]
    Leftover {
        /// The failure.
        cause: Box<ExportError>,
        /// The directory that holds what is left.
        path: PathBuf,
        /// Why it could not be removed.
        #[source]
        source: io::Error,
    },
}

/// What [`export`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exported {
    /// How many artifact files the export holds.
    pub artifacts: usize,
    /// Which attempt succeeded, from 1 to [`EXPORT_ATTEMPTS`].
    pub attempt: u32,
}

/// What [`restore`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Restored {
    /// How many artifact files the state directory holds.
    pub artifacts: usize,
}

/// Writes a portable export of the state directory of `store` to
/// `destination`, which must not exist or be an empty directory; see the
/// module documentation.
pub fn export(store: &Store, destination: &Path) -> Result<Exported, ExportError> {
    let created = claim(destination)?;
    let exported = attempts(store, destination);
    finish(exported, destination, created)
}

/// Restores the export `source` into the state directory `state_dir`,
/// which must not exist or be empty; see the module documentation.
pub fn restore(source: &Path, state_dir: &Path) -> Result<Restored, ExportError> {
    let created = claim(state_dir)?;
    // A daemon that took the lock first owns what is in the directory now,
    // so a failure to lock removes nothing.
    let lock = StateDirLock::acquire(state_dir)?;
    let restored = finish(fill(source, state_dir), state_dir, created);
    drop(lock);
    restored
}

/// Takes `path` for a new export or state directory: creates it with mode
/// 0700 when it does not exist and answers `true`, or narrows an existing
/// empty directory to 0700 and answers `false`.
fn claim(path: &Path) -> Result<bool, ExportError> {
    let not_empty = || ExportError::NotEmpty {
        path: path.to_path_buf(),
    };
    let created = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let mut entries = fs::read_dir(path).map_err(io_error("read", path))?;
            if entries.next().is_some() {
                return Err(not_empty());
            }
            false
        }
        Ok(_) => return Err(not_empty()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match DirBuilder::new().mode(DIR_MODE).create(path) {
                Ok(()) => true,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(not_empty());
                }
                Err(source) => return Err(io_error("create", path)(source)),
            }
        }
        Err(source) => return Err(io_error("read the metadata of", path)(source)),
    };
    fs::set_permissions(path, Permissions::from_mode(DIR_MODE))
        .map_err(io_error("set the mode of", path))?;
    Ok(created)
}

/// Answers `result`, and when it is a failure first removes everything in
/// `path`, and `path` itself when `created`.
fn finish<T>(result: Result<T, ExportError>, path: &Path, created: bool) -> Result<T, ExportError> {
    let cause = match result {
        Ok(value) => {
            if created {
                sync_dir(&parent(path))?;
            }
            return Ok(value);
        }
        Err(cause) => cause,
    };
    let removed = clear(path).and_then(|()| {
        if created {
            fs::remove_dir(path)
        } else {
            Ok(())
        }
    });
    match removed {
        Ok(()) => Err(cause),
        Err(source) => Err(ExportError::Leftover {
            cause: Box::new(cause),
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Takes the export into the empty directory `destination` until one
/// attempt finds every recorded artifact file.
fn attempts(store: &Store, destination: &Path) -> Result<Exported, ExportError> {
    for attempt in 1..=EXPORT_ATTEMPTS {
        if let Some(artifacts) = take(store, destination)? {
            return Ok(Exported { artifacts, attempt });
        }
        clear(destination).map_err(io_error("clear", destination))?;
    }
    Err(ExportError::Unsettled {
        attempts: EXPORT_ATTEMPTS,
    })
}

/// One attempt of an export into the empty directory `destination`: the
/// number of artifact files it copied, or `None` when a recorded file was
/// gone.
fn take(store: &Store, destination: &Path) -> Result<Option<usize>, ExportError> {
    let database = destination.join(DATABASE_FILE);
    store.backup(&database)?;
    let recorded = Store::recorded_artifacts(&database)?;
    let artifacts = ArtifactDir::open(destination)?;
    for record in &recorded {
        let to = artifacts.resolve(&record.relative_path)?;
        let from = store.state_dir().join(&record.relative_path);
        let Some(size) = copy_private(&from, &to)? else {
            return Ok(None);
        };
        check_size(record, &to, size)?;
        artifact::check(&to)?;
    }
    sync_dir(artifacts.path())?;
    sync_dir(destination)?;
    Ok(Some(recorded.len()))
}

/// Restores the export `source` into the empty, locked state directory
/// `state_dir`.
fn fill(source: &Path, state_dir: &Path) -> Result<Restored, ExportError> {
    let database = source.join(DATABASE_FILE);
    let recorded = Store::recorded_artifacts(&database)?;
    let artifacts = ArtifactDir::open(state_dir)?;
    let mut files = Vec::with_capacity(recorded.len());
    for record in &recorded {
        let to = artifacts.resolve(&record.relative_path)?;
        let from = source.join(&record.relative_path);
        let missing = || ExportError::MissingArtifact {
            id: record.id.as_str().to_owned(),
            path: record.relative_path.clone(),
        };
        match fs::symlink_metadata(&from) {
            Ok(metadata) if metadata.is_file() => check_size(record, &from, metadata.len())?,
            Ok(_) => return Err(missing()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(missing()),
            Err(source) => return Err(io_error("read the metadata of", &from)(source)),
        }
        artifact::check(&from)?;
        files.push((record, from, to));
    }

    copy_private(&database, &state_dir.join(DATABASE_FILE))?
        .ok_or_else(|| io_error("copy", &database)(io::Error::from(io::ErrorKind::NotFound)))?;
    for (record, from, to) in &files {
        let size = copy_private(from, to)?.ok_or_else(|| ExportError::MissingArtifact {
            id: record.id.as_str().to_owned(),
            path: record.relative_path.clone(),
        })?;
        check_size(record, to, size)?;
    }
    sync_dir(artifacts.path())?;
    sync_dir(state_dir)?;
    drop(Store::open(state_dir)?);
    Ok(Restored {
        artifacts: files.len(),
    })
}

/// Copies the file `from` to the new file `to`, created with mode 0600 and
/// synced, and answers its size, or `None` when `from` does not exist.
fn copy_private(from: &Path, to: &Path) -> Result<Option<u64>, ExportError> {
    let mut reader = match File::open(from) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_error("open", from)(source)),
    };
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(to)
        .map_err(io_error("create", to))?;
    state_dir::restrict(to)?;
    let size = io::copy(&mut reader, &mut writer).map_err(io_error("copy into", to))?;
    writer.sync_all().map_err(io_error("sync", to))?;
    Ok(Some(size))
}

/// Refuses the file `path` of the artifact `record` when it does not hold
/// `size` bytes, the recorded size.
fn check_size(record: &Artifact, path: &Path, size: u64) -> Result<(), ExportError> {
    if size == record.byte_size {
        Ok(())
    } else {
        Err(ExportError::SizeMismatch {
            id: record.id.as_str().to_owned(),
            path: path.to_path_buf(),
            found: size,
            recorded: record.byte_size,
        })
    }
}

/// Removes every entry of the directory `path`.
fn clear(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// The directory that holds `path`.
fn parent(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn sync_dir(dir: &Path) -> Result<(), ExportError> {
    File::open(dir)
        .and_then(|directory| directory.sync_all())
        .map_err(io_error("sync", dir))
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> ExportError {
    let path = path.to_path_buf();
    move |source| ExportError::Io {
        action,
        path,
        source,
    }
}
