//! The state directory: its selection by flag, variable and platform default,
//! its owner-only modes, and the exclusive daemon lock.
//!
//! Resolution is tested as the pure function it is, with the environment
//! values passed in, so no test reads or changes the process environment.
//! Every path a test creates lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use noetaxis_daemon::state_dir::{
    self, Environment, LOCK_FILE, Platform, STATE_DIR_VAR, StateDirError, StateDirLock,
};

/// A fresh directory for one test, under the target tmp dir; nothing exists
/// inside it.
fn scratch(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("noetaxis-daemon-state-dir")
        .join(test);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn environment(state_dir: Option<&str>, home: Option<&str>, xdg: Option<&str>) -> Environment {
    Environment {
        state_dir: state_dir.map(OsString::from),
        home: home.map(OsString::from),
        xdg_state_home: xdg.map(OsString::from),
    }
}

#[test]
fn the_variable_is_named_noetaxis_state_dir() {
    assert_eq!(STATE_DIR_VAR, "NOETAXIS_STATE_DIR");
}

#[test]
fn the_flag_selects_the_state_directory() {
    let env = environment(None, Some("/home/someone"), None);
    for platform in [Platform::MacOs, Platform::Linux] {
        let resolved = state_dir::resolve(Some(Path::new("/srv/flag")), &env, platform).unwrap();
        assert_eq!(resolved, Path::new("/srv/flag"));
    }
}

#[test]
fn the_variable_selects_the_state_directory_without_the_flag() {
    let env = environment(Some("/srv/variable"), Some("/home/someone"), None);
    for platform in [Platform::MacOs, Platform::Linux] {
        let resolved = state_dir::resolve(None, &env, platform).unwrap();
        assert_eq!(resolved, Path::new("/srv/variable"));
    }
}

#[test]
fn the_flag_wins_over_the_variable() {
    let env = environment(Some("/srv/variable"), Some("/home/someone"), Some("/xdg"));
    for platform in [Platform::MacOs, Platform::Linux] {
        let resolved = state_dir::resolve(Some(Path::new("/srv/flag")), &env, platform).unwrap();
        assert_eq!(resolved, Path::new("/srv/flag"));
    }
}

#[test]
fn an_empty_variable_counts_as_absent_and_an_empty_flag_is_refused() {
    let env = environment(Some(""), Some("/home/someone"), None);
    assert_eq!(
        state_dir::resolve(None, &env, Platform::Linux).unwrap(),
        Path::new("/home/someone/.local/state/noetaxis")
    );
    assert!(matches!(
        state_dir::resolve(Some(Path::new("")), &env, Platform::Linux),
        Err(StateDirError::Empty)
    ));
}

#[test]
fn the_macos_default_is_under_application_support() {
    let env = environment(None, Some("/Users/someone"), Some("/xdg/state"));
    assert_eq!(
        state_dir::resolve(None, &env, Platform::MacOs).unwrap(),
        Path::new("/Users/someone/Library/Application Support/noetaxis")
    );
}

#[test]
fn the_linux_default_is_under_xdg_state_home_else_local_state() {
    let with_xdg = environment(None, Some("/home/someone"), Some("/xdg/state"));
    assert_eq!(
        state_dir::resolve(None, &with_xdg, Platform::Linux).unwrap(),
        Path::new("/xdg/state/noetaxis")
    );
    for xdg in [None, Some(""), Some("relative/state")] {
        let env = environment(None, Some("/home/someone"), xdg);
        assert_eq!(
            state_dir::resolve(None, &env, Platform::Linux).unwrap(),
            Path::new("/home/someone/.local/state/noetaxis"),
            "{xdg:?}"
        );
    }
}

#[test]
fn the_default_without_home_is_a_structured_error() {
    for home in [None, Some("")] {
        let env = environment(None, home, None);
        for platform in [Platform::MacOs, Platform::Linux] {
            let error = state_dir::resolve(None, &env, platform).unwrap_err();
            assert!(matches!(error, StateDirError::NoHome), "{error}");
            assert!(error.to_string().contains("--state-dir"), "{error}");
        }
    }
}

#[test]
fn the_default_of_the_current_platform_lives_under_home() {
    let home = scratch("current-platform-home");
    let env = Environment {
        state_dir: None,
        home: Some(home.clone().into_os_string()),
        xdg_state_home: None,
    };
    let resolved = state_dir::resolve(None, &env, Platform::current()).unwrap();
    let expected = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/noetaxis")
    } else {
        home.join(".local/state/noetaxis")
    };
    assert_eq!(resolved, expected);
    state_dir::create(&resolved).unwrap();
    assert!(resolved.is_dir());
    assert_eq!(mode(&resolved), 0o700);
}

#[test]
fn the_state_directory_is_created_owner_only() {
    let root = scratch("created-0700");
    let dir = root.join("nested/state");
    state_dir::create(&dir).unwrap();
    assert_eq!(mode(&dir), 0o700);
    // Creating it again keeps it.
    state_dir::create(&dir).unwrap();
    assert_eq!(mode(&dir), 0o700);
}

#[test]
fn an_existing_permissive_state_directory_is_narrowed_to_owner_only() {
    let dir = scratch("narrowed-0700");
    fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
    state_dir::create(&dir).unwrap();
    assert_eq!(mode(&dir), 0o700);
}

#[test]
fn private_files_are_created_0600_and_keep_their_content() {
    let dir = scratch("files-0600");
    let fresh = dir.join("fresh");
    drop(state_dir::create_private_file(&fresh).unwrap());
    assert_eq!(mode(&fresh), 0o600);
    assert_eq!(fs::read(&fresh).unwrap(), b"");

    let existing = dir.join("existing");
    fs::write(&existing, b"kept").unwrap();
    fs::set_permissions(&existing, Permissions::from_mode(0o666)).unwrap();
    drop(state_dir::create_private_file(&existing).unwrap());
    assert_eq!(mode(&existing), 0o600);
    assert_eq!(fs::read(&existing).unwrap(), b"kept");
}

#[test]
fn the_lock_is_exclusive_and_names_the_state_directory() {
    let dir = scratch("lock-exclusive");
    let lock = StateDirLock::acquire(&dir).unwrap();
    assert_eq!(lock.state_dir(), dir);
    assert_eq!(mode(&dir.join(LOCK_FILE)), 0o600);

    let error = StateDirLock::acquire(&dir).unwrap_err();
    match &error {
        StateDirError::Locked { state_dir } => assert_eq!(state_dir, &dir),
        other => panic!("expected Locked, got {other:?}"),
    }
    let message = error.to_string();
    assert!(message.contains(&dir.display().to_string()), "{message}");
    assert!(
        message.contains("another noetaxisd holds the state directory"),
        "{message}"
    );
    drop(lock);
}

#[test]
fn the_lock_is_released_when_dropped() {
    let dir = scratch("lock-released");
    let first = StateDirLock::acquire(&dir).unwrap();
    assert!(StateDirLock::acquire(&dir).is_err());
    drop(first);
    let second = StateDirLock::acquire(&dir).unwrap();
    assert!(dir.join(LOCK_FILE).is_file());
    drop(second);
}
