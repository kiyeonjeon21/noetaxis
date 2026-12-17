//! The Keychain secret backend against the real macOS Keychain: a uniquely
//! named item is stored, read back and deleted, and is gone afterwards.
//!
//! It touches the user's Keychain, so it is ignored in the default run and
//! runs only when asked for, on macOS:
//!
//! ```sh
//! cargo test -p noetaxis-daemon --test secret_keychain -- --ignored
//! ```

#![cfg(target_os = "macos")]

use std::time::{SystemTime, UNIX_EPOCH};

use noetaxis_core::Secret;
use noetaxis_daemon::secret::keychain::KeychainBackend;
use noetaxis_daemon::secret::{BackendKind, SecretBackend, SecretError, SecretRef};

/// Deletes the item when the test ends, also when it fails.
struct Cleanup<'a> {
    backend: &'a KeychainBackend,
    reference: SecretRef,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = self.backend.delete(&self.reference);
    }
}

#[test]
#[ignore = "touches the macOS Keychain; run with --ignored on macOS"]
fn an_item_is_stored_read_back_and_deleted() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let item_id = format!("noetaxis-test-{}-{nanos}", std::process::id());
    let backend = KeychainBackend;
    assert_eq!(backend.kind(), BackendKind::Keychain);
    let value = format!("keychain-marker-{nanos} p@ss:w/rd");

    let reference = backend
        .store(&item_id, &Secret::new(value.as_str()))
        .unwrap();
    let _cleanup = Cleanup {
        backend: &backend,
        reference: reference.clone(),
    };
    assert_eq!(
        reference,
        SecretRef::Stored {
            backend: BackendKind::Keychain,
            item_id: item_id.clone(),
        }
    );
    assert_eq!(backend.read(&reference).unwrap().expose(), value);

    // Storing again replaces the password of the same item.
    backend.store(&item_id, &Secret::new("replaced")).unwrap();
    assert_eq!(backend.read(&reference).unwrap().expose(), "replaced");

    backend.delete(&reference).unwrap();
    let error = backend.read(&reference).unwrap_err();
    assert!(matches!(error, SecretError::NotFound { .. }), "{error:?}");
    assert!(!error.to_string().contains("replaced"));
    // Deleting an item that is already gone is no error.
    backend.delete(&reference).unwrap();
}
