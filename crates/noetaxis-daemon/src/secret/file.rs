//! The file secret backend: one owner-only file per item in the directory
//! [`SECRETS_DIR`] of the state directory.
//!
//! The directory is created 0700 and each item file 0600, with
//! `create_new` so an existing item is never overwritten; reading an item
//! refuses a file that is no longer owner-only.
//! The secret is the file's whole content.
//!
//! This backend needs no desktop keyring, so it works on any host, but it
//! is weaker than the Keychain: the secret sits unencrypted on disk,
//! protected by file permissions alone, and is readable by anyone who can
//! read the state directory as its owner or as root.

use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use noetaxis_core::Secret;

use super::{BackendKind, SecretBackend, SecretError, SecretRef, check_item_id, stored_item};

/// The directory of the item files, in the state directory.
pub const SECRETS_DIR: &str = "secrets";

/// The mode of the directory of the item files.
pub const DIR_MODE: u32 = 0o700;

/// The mode of an item file.
pub const FILE_MODE: u32 = 0o600;

/// The file backend in one state directory.
#[derive(Debug)]
pub struct FileBackend {
    dir: PathBuf,
}

impl FileBackend {
    /// Opens the backend in the existing `state_dir`, creating its
    /// directory when needed and setting that directory's mode to
    /// [`DIR_MODE`].
    pub fn open(state_dir: &Path) -> Result<Self, SecretError> {
        let dir = state_dir.join(SECRETS_DIR);
        let io_error = |action| {
            let path = dir.clone();
            move |source| SecretError::Io {
                action,
                path,
                source,
            }
        };
        match DirBuilder::new().mode(DIR_MODE).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error("create the secrets directory")(error)),
        }
        let metadata = fs::symlink_metadata(&dir)
            .map_err(io_error("read the metadata of the secrets directory"))?;
        if !metadata.is_dir() {
            return Err(io_error("use the secrets directory")(io::Error::new(
                io::ErrorKind::NotADirectory,
                "not a directory",
            )));
        }
        fs::set_permissions(&dir, Permissions::from_mode(DIR_MODE))
            .map_err(io_error("set the mode of the secrets directory"))?;
        Ok(Self { dir })
    }

    /// The directory of the item files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of the item `item_id`.
    pub fn item_path(&self, item_id: &str) -> Result<PathBuf, SecretError> {
        check_item_id(item_id)?;
        Ok(self.dir.join(item_id))
    }
}

impl SecretBackend for FileBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::File
    }

    fn store(&self, item_id: &str, secret: &Secret) -> Result<SecretRef, SecretError> {
        let path = self.item_path(item_id)?;
        let io_error = |action| {
            let path = path.clone();
            move |source| SecretError::Io {
                action,
                path,
                source,
            }
        };
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(SecretError::ItemExists {
                    backend: self.kind(),
                    item_id: item_id.to_owned(),
                });
            }
            Err(error) => return Err(io_error("create the secret file")(error)),
        };
        let written = fs::set_permissions(&path, Permissions::from_mode(FILE_MODE))
            .and_then(|()| file.write_all(secret.expose().as_bytes()))
            .and_then(|()| file.sync_all());
        if let Err(error) = written {
            drop(file);
            // The half-written item is of no use; a failure to remove it
            // leaves a file a later store of the same ID refuses.
            let _ = fs::remove_file(&path);
            return Err(io_error("write the secret file")(error));
        }
        Ok(SecretRef::Stored {
            backend: self.kind(),
            item_id: item_id.to_owned(),
        })
    }

    fn read(&self, reference: &SecretRef) -> Result<Secret, SecretError> {
        let item_id = stored_item(reference, self.kind())?;
        let path = self.item_path(item_id)?;
        if let Err(error) = fs::symlink_metadata(&path)
            && error.kind() == io::ErrorKind::NotFound
        {
            return Err(SecretError::NotFound {
                backend: self.kind(),
                item_id: item_id.to_owned(),
            });
        }
        super::read_owner_only(&path).map(Secret::new)
    }

    fn delete(&self, reference: &SecretRef) -> Result<(), SecretError> {
        let item_id = stored_item(reference, self.kind())?;
        let path = self.item_path(item_id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(SecretError::Io {
                action: "remove the secret file",
                path,
                source,
            }),
        }
    }
}
