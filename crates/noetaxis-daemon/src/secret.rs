//! Source credentials: references to secrets, the backends that keep the
//! secrets the daemon stores, and the resolver that turns a reference into
//! a [`Secret`].
//!
//! What the daemon writes anywhere, such as its store, is a [`SecretRef`],
//! never a value:
//!
//! - [`SecretRef::Env`] names an environment variable of the daemon, read
//!   when the secret is needed.
//! - [`SecretRef::File`] names an absolute path of a regular, owner-only
//!   file, read when the secret is needed; one line ending at its end is
//!   not part of the secret.
//! - [`SecretRef::Stored`] names an item the daemon stored in a
//!   [`SecretBackend`], by the backend's name and the item ID.
//!
//! Two backends exist, selected by `noetaxisd run --secret-backend` or
//! [`SECRET_BACKEND_VAR`]:
//!
//! - [`BackendKind::Keychain`], macOS only and the default there: a generic
//!   password of the macOS Keychain, with the service name
//!   [`keychain::KEYCHAIN_SERVICE`] and the item ID as its account.
//! - [`BackendKind::File`], the default elsewhere and the one for hosts
//!   without a desktop keyring: one owner-only file per item in
//!   [`file::SECRETS_DIR`] of the state directory.
//!
//! The [`Resolver`] reads environment and file references itself, asks the
//! backend for stored ones, and registers every value it resolves or stores
//! with the log's [`Redactor`].
//! No error of this module holds a secret value; a file is named by its
//! path, never by its content.

pub mod file;
#[cfg(target_os = "macos")]
pub mod keychain;

use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use noetaxis_core::Secret;
use serde::{Deserialize, Serialize};

use crate::logging::Redactor;

/// The environment variable that selects the secret backend of
/// `noetaxisd run` when its `--secret-backend` flag is not given.
pub const SECRET_BACKEND_VAR: &str = "NOETAXIS_SECRET_BACKEND";

/// The longest item ID a backend accepts.
pub const MAX_ITEM_ID_LEN: usize = 128;

/// A secret backend, by the name the flag, the environment variable and a
/// [`SecretRef::Stored`] use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    /// The macOS Keychain.
    Keychain,
    /// Owner-only files in the state directory.
    File,
}

impl BackendKind {
    /// Every backend.
    pub const ALL: [Self; 2] = [Self::Keychain, Self::File];

    /// The backend of a run that selects none: the Keychain on macOS, the
    /// file backend elsewhere.
    pub fn platform_default() -> Self {
        if cfg!(target_os = "macos") {
            Self::Keychain
        } else {
            Self::File
        }
    }

    /// The backend's name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keychain => "keychain",
            Self::File => "file",
        }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A secret backend name that is none of [`BackendKind::ALL`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown secret backend {0:?}; expected keychain or file")]
pub struct UnknownBackend(String);

impl FromStr for BackendKind {
    type Err = UnknownBackend;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == name)
            .ok_or_else(|| UnknownBackend(name.to_owned()))
    }
}

/// Where a secret is found; serializable, and never the secret itself.
///
/// Its JSON form is tagged by `type`: `{"type":"env","name":"PGPASSWORD"}`,
/// `{"type":"file","path":"/home/me/.pgpass-app"}` or
/// `{"type":"stored","backend":"keychain","item_id":"src_..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SecretRef {
    /// An environment variable of the daemon.
    Env {
        /// The variable's name.
        name: String,
    },
    /// An absolute path of an owner-only regular file.
    File {
        /// The file's path.
        path: PathBuf,
    },
    /// An item the daemon stored in a backend.
    Stored {
        /// The backend that holds it.
        backend: BackendKind,
        /// The item's ID in that backend.
        item_id: String,
    },
}

/// Everything that can go wrong with a secret; no variant holds a secret
/// value.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The backend does not exist on this platform.
    #[error(
        "the {backend} secret backend is not available on this platform; select the file backend"
    )]
    Unsupported {
        /// The backend asked for.
        backend: BackendKind,
    },

    /// An item ID is empty, too long, or holds a character other than an
    /// ASCII letter, digit, `_` or `-`.
    #[error("{item_id:?} is not a valid secret item ID")]
    InvalidItemId {
        /// The item ID.
        item_id: String,
    },

    /// A reference names an item of another backend, or no item.
    #[error("the reference does not name an item of the {backend} secret backend")]
    WrongBackend {
        /// The backend asked.
        backend: BackendKind,
    },

    /// The backend holds no such item.
    #[error("the {backend} secret backend holds no item {item_id}")]
    NotFound {
        /// The backend asked.
        backend: BackendKind,
        /// The item ID.
        item_id: String,
    },

    /// The backend already holds an item with this ID.
    #[error("the {backend} secret backend already holds an item {item_id}")]
    ItemExists {
        /// The backend asked.
        backend: BackendKind,
        /// The item ID.
        item_id: String,
    },

    /// A stored item is not UTF-8 text.
    #[error("the item {item_id} of the {backend} secret backend is not UTF-8 text")]
    ItemNotUnicode {
        /// The backend asked.
        backend: BackendKind,
        /// The item ID.
        item_id: String,
    },

    /// An environment variable name is not a portable one: an ASCII letter
    /// or `_`, then ASCII letters, digits or `_`.
    #[error("{name:?} is not a valid environment variable name")]
    InvalidEnvName {
        /// The name.
        name: String,
    },

    /// A referenced environment variable is not set.
    #[error("the environment variable {name} is not set")]
    EnvMissing {
        /// The variable's name.
        name: String,
    },

    /// A referenced environment variable is not UTF-8.
    #[error("the environment variable {name} is not UTF-8")]
    EnvNotUnicode {
        /// The variable's name.
        name: String,
    },

    /// A referenced environment variable is empty.
    #[error("the environment variable {name} is empty")]
    EnvEmpty {
        /// The variable's name.
        name: String,
    },

    /// A referenced secret file is not given by an absolute path.
    #[error("the secret file {} is not an absolute path", path.display())]
    FileNotAbsolute {
        /// The path as given.
        path: PathBuf,
    },

    /// A secret file is not a regular file.
    #[error("the secret file {} is not a regular file", path.display())]
    NotRegularFile {
        /// The file's path.
        path: PathBuf,
    },

    /// A secret file grants its group or others some access.
    #[error(
        "the secret file {} must be owner-only (mode 0600 or narrower), not {mode:04o}",
        path.display()
    )]
    NotOwnerOnly {
        /// The file's path.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
    },

    /// A referenced secret file is not UTF-8 text.
    #[error("the secret file {} is not UTF-8 text", path.display())]
    FileNotUnicode {
        /// The file's path.
        path: PathBuf,
    },

    /// A referenced secret file holds no secret.
    #[error("the secret file {} is empty", path.display())]
    FileEmpty {
        /// The file's path.
        path: PathBuf,
    },

    /// A file or directory of a secret could not be read, written or
    /// removed.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The path at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },

    /// The macOS Keychain refused an operation.
    #[error("the macOS Keychain cannot {action} the item {item_id}: {message}")]
    Keychain {
        /// What was being done.
        action: &'static str,
        /// The item ID.
        item_id: String,
        /// The Keychain's message and status code.
        message: String,
    },
}

/// Keeps the secrets the daemon stores, each under an item ID.
pub trait SecretBackend: fmt::Debug + Send + Sync {
    /// Which backend this is.
    fn kind(&self) -> BackendKind;

    /// Stores `secret` as the item `item_id` and returns the reference to
    /// it.
    fn store(&self, item_id: &str, secret: &Secret) -> Result<SecretRef, SecretError>;

    /// The secret of the item `reference` names.
    fn read(&self, reference: &SecretRef) -> Result<Secret, SecretError>;

    /// Deletes the item `reference` names; an item that is already gone is
    /// no error.
    fn delete(&self, reference: &SecretRef) -> Result<(), SecretError>;
}

/// Opens the backend `kind`, the file backend in `state_dir`.
///
/// Opening the Keychain backend does not touch the Keychain; the Keychain
/// backend on a platform other than macOS is [`SecretError::Unsupported`].
pub fn open(kind: BackendKind, state_dir: &Path) -> Result<Arc<dyn SecretBackend>, SecretError> {
    match kind {
        BackendKind::File => Ok(Arc::new(file::FileBackend::open(state_dir)?)),
        #[cfg(target_os = "macos")]
        BackendKind::Keychain => Ok(Arc::new(keychain::KeychainBackend)),
        #[cfg(not(target_os = "macos"))]
        BackendKind::Keychain => Err(SecretError::Unsupported { backend: kind }),
    }
}

/// Resolves references to secrets, registering every value it handles
/// with the log's redactor.
#[derive(Debug, Clone)]
pub struct Resolver {
    backend: Arc<dyn SecretBackend>,
    redactor: Redactor,
}

impl Resolver {
    /// A resolver over `backend` that registers values with `redactor`.
    pub fn new(backend: Arc<dyn SecretBackend>, redactor: Redactor) -> Self {
        Self { backend, redactor }
    }

    /// The backend stored secrets go to.
    pub fn backend(&self) -> &dyn SecretBackend {
        self.backend.as_ref()
    }

    /// The secret `reference` names: an environment variable or a file read
    /// now, or an item of the backend.
    pub fn resolve(&self, reference: &SecretRef) -> Result<Secret, SecretError> {
        let secret = match reference {
            SecretRef::Env { name } => {
                check_env_name(name)?;
                env_secret(name, std::env::var_os(name))?
            }
            SecretRef::File { path } => file_secret(path)?,
            SecretRef::Stored { .. } => self.backend.read(reference)?,
        };
        self.redactor.register(secret.expose());
        Ok(secret)
    }

    /// Stores `secret` in the backend as the item `item_id`.
    pub fn store(&self, item_id: &str, secret: &Secret) -> Result<SecretRef, SecretError> {
        self.redactor.register(secret.expose());
        self.backend.store(item_id, secret)
    }

    /// Deletes the item of a [`SecretRef::Stored`]; a variable or a file the
    /// daemon did not store is left alone.
    pub fn delete(&self, reference: &SecretRef) -> Result<(), SecretError> {
        match reference {
            SecretRef::Stored { .. } => self.backend.delete(reference),
            SecretRef::Env { .. } | SecretRef::File { .. } => Ok(()),
        }
    }
}

/// Refuses an item ID a backend cannot use as a file name or an account.
pub fn check_item_id(item_id: &str) -> Result<(), SecretError> {
    let valid = !item_id.is_empty()
        && item_id.len() <= MAX_ITEM_ID_LEN
        && item_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(SecretError::InvalidItemId {
            item_id: item_id.to_owned(),
        })
    }
}

/// The item ID of `reference` when it is an item of `backend`.
fn stored_item(reference: &SecretRef, backend: BackendKind) -> Result<&str, SecretError> {
    match reference {
        SecretRef::Stored {
            backend: named,
            item_id,
        } if *named == backend => {
            check_item_id(item_id)?;
            Ok(item_id)
        }
        _ => Err(SecretError::WrongBackend { backend }),
    }
}

fn check_env_name(name: &str) -> Result<(), SecretError> {
    let mut bytes = name.bytes();
    let valid = bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if valid {
        Ok(())
    } else {
        Err(SecretError::InvalidEnvName {
            name: name.to_owned(),
        })
    }
}

/// The secret of the environment variable `name`, whose value is `value`.
fn env_secret(name: &str, value: Option<std::ffi::OsString>) -> Result<Secret, SecretError> {
    let name = || name.to_owned();
    let value = value.ok_or_else(|| SecretError::EnvMissing { name: name() })?;
    let value = value
        .into_string()
        .map_err(|_| SecretError::EnvNotUnicode { name: name() })?;
    if value.is_empty() {
        return Err(SecretError::EnvEmpty { name: name() });
    }
    Ok(Secret::new(value))
}

/// The secret of the file at the absolute `path`: its text without one line
/// ending at its end.
fn file_secret(path: &Path) -> Result<Secret, SecretError> {
    if !path.is_absolute() {
        return Err(SecretError::FileNotAbsolute {
            path: path.to_path_buf(),
        });
    }
    let text = read_owner_only(path)?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if text.is_empty() {
        return Err(SecretError::FileEmpty {
            path: path.to_path_buf(),
        });
    }
    Ok(Secret::new(text))
}

/// The text of the regular, owner-only file at `path`.
///
/// The file is checked before it is opened, so a FIFO is never opened, and
/// again through the open handle, so a file swapped in between is refused.
pub(crate) fn read_owner_only(path: &Path) -> Result<String, SecretError> {
    let io_error = |action| {
        let path = path.to_path_buf();
        move |source| SecretError::Io {
            action,
            path,
            source,
        }
    };
    check_owner_only(
        path,
        &fs::metadata(path).map_err(io_error("read the metadata of the secret file"))?,
    )?;
    let mut file = File::open(path).map_err(io_error("open the secret file"))?;
    check_owner_only(
        path,
        &file
            .metadata()
            .map_err(io_error("read the metadata of the secret file"))?,
    )?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(io_error("read the secret file"))?;
    String::from_utf8(bytes).map_err(|_| SecretError::FileNotUnicode {
        path: path.to_path_buf(),
    })
}

fn check_owner_only(path: &Path, metadata: &Metadata) -> Result<(), SecretError> {
    if !metadata.is_file() {
        return Err(SecretError::NotRegularFile {
            path: path.to_path_buf(),
        });
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(SecretError::NotOwnerOnly {
            path: path.to_path_buf(),
            mode,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn backend_names_parse_and_the_platform_default_follows_the_os() {
        for kind in BackendKind::ALL {
            assert_eq!(kind.as_str().parse::<BackendKind>(), Ok(kind));
        }
        assert_eq!(
            "Keychain".parse::<BackendKind>().unwrap_err().to_string(),
            "unknown secret backend \"Keychain\"; expected keychain or file"
        );
        let expected = if cfg!(target_os = "macos") {
            BackendKind::Keychain
        } else {
            BackendKind::File
        };
        assert_eq!(BackendKind::platform_default(), expected);
    }

    #[test]
    fn references_serialize_tagged_and_without_a_value() {
        let references = [
            (
                SecretRef::Env {
                    name: "PGPASSWORD".to_owned(),
                },
                r#"{"type":"env","name":"PGPASSWORD"}"#,
            ),
            (
                SecretRef::File {
                    path: PathBuf::from("/home/me/pw"),
                },
                r#"{"type":"file","path":"/home/me/pw"}"#,
            ),
            (
                SecretRef::Stored {
                    backend: BackendKind::Keychain,
                    item_id: "src_1".to_owned(),
                },
                r#"{"type":"stored","backend":"keychain","item_id":"src_1"}"#,
            ),
        ];
        for (reference, json) in references {
            assert_eq!(serde_json::to_string(&reference).unwrap(), json);
            assert_eq!(serde_json::from_str::<SecretRef>(json).unwrap(), reference);
        }
    }

    #[test]
    fn an_env_reference_resolves_to_the_variable_s_value() {
        let secret = env_secret("APP_PW", Some(OsString::from("s3cret"))).unwrap();
        assert_eq!(secret.expose(), "s3cret");
    }

    #[test]
    fn a_missing_empty_or_non_utf8_variable_is_refused_by_name_only() {
        let missing = env_secret("APP_PW", None).unwrap_err();
        assert_eq!(
            missing.to_string(),
            "the environment variable APP_PW is not set"
        );
        let empty = env_secret("APP_PW", Some(OsString::new())).unwrap_err();
        assert_eq!(
            empty.to_string(),
            "the environment variable APP_PW is empty"
        );
        let bytes = OsString::from_vec(vec![b's', 0xff, b'x']);
        let invalid = env_secret("APP_PW", Some(bytes)).unwrap_err();
        assert_eq!(
            invalid.to_string(),
            "the environment variable APP_PW is not UTF-8"
        );
    }

    #[test]
    fn only_portable_variable_names_are_accepted() {
        for name in ["PGPASSWORD", "_X", "a1_b2"] {
            check_env_name(name).unwrap();
        }
        for name in ["", "1X", "A=B", "A B", "A\0B", "Ä"] {
            assert!(matches!(
                check_env_name(name),
                Err(SecretError::InvalidEnvName { .. })
            ));
        }
    }

    /// A backend in memory, which counts its deletes.
    #[derive(Debug, Default)]
    struct Memory {
        items: Mutex<HashMap<String, String>>,
        deletes: Mutex<usize>,
    }

    impl SecretBackend for Memory {
        fn kind(&self) -> BackendKind {
            BackendKind::File
        }

        fn store(&self, item_id: &str, secret: &Secret) -> Result<SecretRef, SecretError> {
            self.items
                .lock()
                .unwrap()
                .insert(item_id.to_owned(), secret.expose().to_owned());
            Ok(SecretRef::Stored {
                backend: self.kind(),
                item_id: item_id.to_owned(),
            })
        }

        fn read(&self, reference: &SecretRef) -> Result<Secret, SecretError> {
            let item_id = stored_item(reference, self.kind())?;
            let items = self.items.lock().unwrap();
            items
                .get(item_id)
                .map(Secret::new)
                .ok_or_else(|| SecretError::NotFound {
                    backend: self.kind(),
                    item_id: item_id.to_owned(),
                })
        }

        fn delete(&self, reference: &SecretRef) -> Result<(), SecretError> {
            let item_id = stored_item(reference, self.kind())?;
            *self.deletes.lock().unwrap() += 1;
            self.items.lock().unwrap().remove(item_id);
            Ok(())
        }
    }

    #[test]
    fn the_resolver_refuses_a_bad_variable_name_before_reading_it() {
        let resolver = Resolver::new(Arc::new(Memory::default()), Redactor::new());
        let error = resolver
            .resolve(&SecretRef::Env {
                name: "A=B".to_owned(),
            })
            .unwrap_err();
        assert!(matches!(error, SecretError::InvalidEnvName { .. }));
    }

    #[test]
    fn the_resolver_delegates_stored_items_and_registers_their_values() {
        let backend = Arc::new(Memory::default());
        let redactor = Redactor::new();
        let resolver = Resolver::new(
            Arc::clone(&backend) as Arc<dyn SecretBackend>,
            redactor.clone(),
        );
        let reference = resolver
            .store("src_1", &Secret::new("stored-value"))
            .unwrap();
        assert_eq!(redactor.redact("x stored-value"), "x [REDACTED]");
        let other = Redactor::new();
        let reader = Resolver::new(
            Arc::clone(&backend) as Arc<dyn SecretBackend>,
            other.clone(),
        );
        assert_eq!(reader.resolve(&reference).unwrap().expose(), "stored-value");
        assert_eq!(other.redact("x stored-value"), "x [REDACTED]");
        assert_eq!(resolver.backend().kind(), BackendKind::File);

        let env = SecretRef::Env {
            name: "UNUSED".to_owned(),
        };
        resolver.delete(&env).unwrap();
        assert_eq!(*backend.deletes.lock().unwrap(), 0);
        resolver.delete(&reference).unwrap();
        assert_eq!(*backend.deletes.lock().unwrap(), 1);
        assert!(matches!(
            resolver.resolve(&reference),
            Err(SecretError::NotFound { .. })
        ));
    }

    #[test]
    fn a_relative_secret_file_is_refused_by_path() {
        let error = file_secret(Path::new("pw.txt")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "the secret file pw.txt is not an absolute path"
        );
    }

    #[test]
    fn item_ids_are_short_ascii_words() {
        for item_id in ["src_0123", "a-b", "Z"] {
            check_item_id(item_id).unwrap();
        }
        let long = "x".repeat(MAX_ITEM_ID_LEN + 1);
        for item_id in ["", "a/b", "..", "a b", "é", long.as_str()] {
            assert!(matches!(
                check_item_id(item_id),
                Err(SecretError::InvalidItemId { .. })
            ));
        }
    }

    #[test]
    fn a_reference_of_another_backend_names_no_item() {
        let env = SecretRef::Env {
            name: "X".to_owned(),
        };
        let keychain = SecretRef::Stored {
            backend: BackendKind::Keychain,
            item_id: "src_1".to_owned(),
        };
        for reference in [env, keychain] {
            assert!(matches!(
                stored_item(&reference, BackendKind::File),
                Err(SecretError::WrongBackend {
                    backend: BackendKind::File
                })
            ));
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_keychain_backend_is_unsupported_off_macos() {
        let error = open(BackendKind::Keychain, Path::new("/nonexistent")).unwrap_err();
        assert!(matches!(
            error,
            SecretError::Unsupported {
                backend: BackendKind::Keychain
            }
        ));
    }
}
