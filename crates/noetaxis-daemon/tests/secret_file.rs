//! The file secret backend and file references on real files: the secrets
//! directory is 0700 and each item 0600, an item reads back and is gone
//! after its delete, an existing item is never overwritten, and an item or a
//! referenced file that is not owner-only, not regular or not absolute is
//! refused with an error that names the path and never the content.
//!
//! Every path lives under `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use noetaxis_core::Secret;
use noetaxis_daemon::logging::Redactor;
use noetaxis_daemon::secret::file::{FileBackend, SECRETS_DIR};
use noetaxis_daemon::secret::{self, BackendKind, Resolver, SecretBackend, SecretError, SecretRef};

use scratch_support::Scratch;

/// A fresh state directory for one test, mode 0700 like a real one.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-secret-file", test);
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    dir
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn stored(item_id: &str) -> SecretRef {
    SecretRef::Stored {
        backend: BackendKind::File,
        item_id: item_id.to_owned(),
    }
}

#[test]
fn an_item_is_an_owner_only_file_that_reads_back_and_is_gone_after_delete() {
    let state_dir = scratch("round_trip");
    let backend = FileBackend::open(&state_dir).unwrap();
    assert_eq!(backend.dir(), state_dir.join(SECRETS_DIR));
    assert_eq!(mode(backend.dir()), 0o700);

    let value = "pa:ss@w/rd\nwith a newline";
    let reference = backend
        .store("src_round_trip", &Secret::new(value))
        .unwrap();
    assert_eq!(reference, stored("src_round_trip"));
    let path = backend.item_path("src_round_trip").unwrap();
    assert_eq!(path, backend.dir().join("src_round_trip"));
    assert_eq!(mode(&path), 0o600);
    assert_eq!(fs::read_to_string(&path).unwrap(), value);
    assert_eq!(backend.read(&reference).unwrap().expose(), value);

    backend.delete(&reference).unwrap();
    assert!(!path.exists());
    assert!(matches!(
        backend.read(&reference),
        Err(SecretError::NotFound { .. })
    ));
    // Deleting an item that is already gone is no error.
    backend.delete(&reference).unwrap();
}

#[test]
fn opening_again_keeps_the_items_and_narrows_the_directory_mode() {
    let state_dir = scratch("reopen");
    let backend = FileBackend::open(&state_dir).unwrap();
    let reference = backend.store("src_kept", &Secret::new("kept")).unwrap();
    fs::set_permissions(backend.dir(), Permissions::from_mode(0o755)).unwrap();

    let reopened = secret::open(BackendKind::File, &state_dir).unwrap();
    assert_eq!(reopened.kind(), BackendKind::File);
    assert_eq!(mode(&state_dir.join(SECRETS_DIR)), 0o700);
    assert_eq!(reopened.read(&reference).unwrap().expose(), "kept");
}

#[test]
fn an_existing_item_is_never_overwritten() {
    let state_dir = scratch("exists");
    let backend = FileBackend::open(&state_dir).unwrap();
    backend.store("src_once", &Secret::new("first")).unwrap();
    let error = backend
        .store("src_once", &Secret::new("second"))
        .unwrap_err();
    assert!(matches!(error, SecretError::ItemExists { .. }), "{error:?}");
    assert!(!error.to_string().contains("second"));
    assert_eq!(backend.read(&stored("src_once")).unwrap().expose(), "first");
}

#[test]
fn an_item_that_is_no_longer_owner_only_is_refused_by_path() {
    let state_dir = scratch("wrong_mode");
    let backend = FileBackend::open(&state_dir).unwrap();
    let reference = backend
        .store("src_open", &Secret::new("readable-marker"))
        .unwrap();
    let path = backend.item_path("src_open").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    let error = backend.read(&reference).unwrap_err();
    assert!(
        matches!(error, SecretError::NotOwnerOnly { mode: 0o644, .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains(&path.display().to_string()), "{message}");
    assert!(message.contains("0644"), "{message}");
    assert!(!message.contains("readable-marker"), "{message}");
}

#[test]
fn invalid_item_ids_and_other_backends_references_are_refused() {
    let state_dir = scratch("invalid");
    let backend = FileBackend::open(&state_dir).unwrap();
    for item_id in ["", "../escape", "a/b", "a b"] {
        assert!(matches!(
            backend.store(item_id, &Secret::new("x")),
            Err(SecretError::InvalidItemId { .. })
        ));
    }
    let keychain = SecretRef::Stored {
        backend: BackendKind::Keychain,
        item_id: "src_1".to_owned(),
    };
    assert!(matches!(
        backend.read(&keychain),
        Err(SecretError::WrongBackend { .. })
    ));
    assert!(matches!(
        backend.delete(&keychain),
        Err(SecretError::WrongBackend { .. })
    ));
    assert_eq!(fs::read_dir(backend.dir()).unwrap().count(), 0);
}

fn resolver(state_dir: &Path, redactor: &Redactor) -> Resolver {
    Resolver::new(
        Arc::new(FileBackend::open(state_dir).unwrap()),
        redactor.clone(),
    )
}

#[test]
fn a_file_reference_resolves_without_its_final_line_ending_and_is_registered() {
    let state_dir = scratch("file_reference");
    let redactor = Redactor::new();
    let resolver = resolver(&state_dir, &redactor);
    let path = state_dir.join("pw");
    for (content, expected) in [
        ("file-marker\n", "file-marker"),
        ("file-marker\r\n", "file-marker"),
        ("file-marker", "file-marker"),
        ("two\nlines\n", "two\nlines"),
    ] {
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        let secret = resolver
            .resolve(&SecretRef::File { path: path.clone() })
            .unwrap();
        assert_eq!(secret.expose(), expected);
    }
    assert_eq!(redactor.redact("x file-marker"), "x [REDACTED]");
    // A reference the daemon did not store is never deleted.
    resolver
        .delete(&SecretRef::File { path: path.clone() })
        .unwrap();
    assert!(path.exists());
}

#[test]
fn a_file_reference_that_is_open_not_regular_relative_or_empty_is_refused_by_path() {
    let state_dir = scratch("file_reference_refused");
    let resolver = resolver(&state_dir, &Redactor::new());
    let path = state_dir.join("pw");
    fs::write(&path, "refused-marker").unwrap();

    for mode in [0o644, 0o640, 0o604] {
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        let error = resolver
            .resolve(&SecretRef::File { path: path.clone() })
            .unwrap_err();
        assert!(
            matches!(error, SecretError::NotOwnerOnly { .. }),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(!message.contains("refused-marker"), "{message}");
    }

    let directory = state_dir.join("dir");
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        resolver.resolve(&SecretRef::File { path: directory }),
        Err(SecretError::NotRegularFile { .. })
    ));

    assert!(matches!(
        resolver.resolve(&SecretRef::File {
            path: "relative/pw".into()
        }),
        Err(SecretError::FileNotAbsolute { .. })
    ));

    let missing = state_dir.join("missing");
    let error = resolver
        .resolve(&SecretRef::File {
            path: missing.clone(),
        })
        .unwrap_err();
    assert!(matches!(error, SecretError::Io { .. }), "{error:?}");
    assert!(error.to_string().contains(&missing.display().to_string()));

    fs::write(&path, "\n").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(
        resolver.resolve(&SecretRef::File { path: path.clone() }),
        Err(SecretError::FileEmpty { .. })
    ));

    fs::write(&path, [b'a', 0xff]).unwrap();
    let error = resolver
        .resolve(&SecretRef::File { path: path.clone() })
        .unwrap_err();
    assert!(
        matches!(error, SecretError::FileNotUnicode { .. }),
        "{error:?}"
    );
}
