//! The Keychain secret backend, macOS only: each item is a generic password
//! of the user's default Keychain with the service name
//! [`KEYCHAIN_SERVICE`] and the item ID as its account.
//!
//! It goes through `security_framework::passwords`, whose functions wrap
//! `SecItemAdd`, `SecItemUpdate`, `SecItemCopyMatching` and `SecItemDelete`;
//! storing an existing item replaces its password.
//! The Keychain encrypts the password at rest and lets only the program that
//! stored it read it without asking the user.

use noetaxis_core::Secret;
use security_framework::passwords::{self, PasswordOptions};

use super::{BackendKind, SecretBackend, SecretError, SecretRef, check_item_id, stored_item};

/// The service name of every item the daemon stores in the Keychain.
pub const KEYCHAIN_SERVICE: &str = "noetaxisd";

/// `errSecItemNotFound`, the status of a query or delete that matched no
/// item (`security-framework-sys` 2.17.0, `src/base.rs`).
const ITEM_NOT_FOUND: i32 = -25300;

/// The Keychain backend; it holds no state, and creating it does not touch
/// the Keychain.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeychainBackend;

impl KeychainBackend {
    fn refused(
        action: &'static str,
        item_id: &str,
        error: security_framework::base::Error,
    ) -> SecretError {
        SecretError::Keychain {
            action,
            item_id: item_id.to_owned(),
            message: format!("{error} (status {})", error.code()),
        }
    }

    fn not_found(&self, item_id: &str) -> SecretError {
        SecretError::NotFound {
            backend: self.kind(),
            item_id: item_id.to_owned(),
        }
    }
}

impl SecretBackend for KeychainBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Keychain
    }

    fn store(&self, item_id: &str, secret: &Secret) -> Result<SecretRef, SecretError> {
        check_item_id(item_id)?;
        passwords::set_generic_password(KEYCHAIN_SERVICE, item_id, secret.expose().as_bytes())
            .map_err(|error| Self::refused("store", item_id, error))?;
        Ok(SecretRef::Stored {
            backend: self.kind(),
            item_id: item_id.to_owned(),
        })
    }

    fn read(&self, reference: &SecretRef) -> Result<Secret, SecretError> {
        let item_id = stored_item(reference, self.kind())?;
        let bytes = passwords::generic_password(PasswordOptions::new_generic_password(
            KEYCHAIN_SERVICE,
            item_id,
        ))
        .map_err(|error| {
            if error.code() == ITEM_NOT_FOUND {
                self.not_found(item_id)
            } else {
                Self::refused("read", item_id, error)
            }
        })?;
        String::from_utf8(bytes)
            .map(Secret::new)
            .map_err(|_| SecretError::ItemNotUnicode {
                backend: self.kind(),
                item_id: item_id.to_owned(),
            })
    }

    fn delete(&self, reference: &SecretRef) -> Result<(), SecretError> {
        let item_id = stored_item(reference, self.kind())?;
        match passwords::delete_generic_password(KEYCHAIN_SERVICE, item_id) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
            Err(error) => Err(Self::refused("delete", item_id, error)),
        }
    }
}
