//! Scratch paths of the daemon tests, under `CARGO_TARGET_TMPDIR`.
//!
//! Each call to [`scratch`] returns a path that no other call, in this or any
//! other process, returns: its name holds the test's name, the process ID, the
//! time in nanoseconds and a counter of the process.
//! So test binaries that run several times at once, or several copies of one
//! test binary, never share a state directory, a store or a lock file, and no
//! test removes a path that another run could be using.
//!
//! A [`Scratch`] removes its path when it is dropped by a test that passes, and
//! leaves it in place when the test panics, for a look at what it held.
//!
//! Every test binary that includes this module uses all of it: [`scratch`] and
//! [`Scratch`] as a [`Path`].

use std::ffi::OsStr;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

/// The calls to [`scratch`] this process made so far.
static CALLS: AtomicU64 = AtomicU64::new(0);

/// A path owned by one test, removed with what it holds when the test passes.
#[derive(Debug)]
pub struct Scratch {
    path: PathBuf,
}

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<OsStr> for Scratch {
    fn as_ref(&self) -> &OsStr {
        self.path.as_os_str()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !thread::panicking() {
            // Nothing else uses the path, so a failure to remove it, such as
            // a test that never created it, leaves at most a stray directory.
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// A path for `test` in the directory `group` under `CARGO_TARGET_TMPDIR`, that
/// no other call returns.
/// Its parent exists and the path itself does not exist yet.
pub fn scratch(group: &str, test: &str) -> Scratch {
    let parent = Path::new(env!("CARGO_TARGET_TMPDIR")).join(group);
    fs::create_dir_all(&parent).unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let path = parent.join(format!("{test}-{}-{nanos}-{call}", std::process::id()));
    assert!(!path.exists(), "{} is already taken", path.display());
    Scratch { path }
}
