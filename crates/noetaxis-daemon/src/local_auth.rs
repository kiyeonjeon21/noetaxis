//! Local client authentication: the local token and the two files through
//! which a client on the same machine finds and authenticates to the daemon.
//!
//! Each `noetaxisd run` mints a new [`LocalToken`] of [`TOKEN_BYTES`] random
//! bytes from the operating system's generator and, once its listener is
//! bound, [`publish`]es two files in the state directory, both owner-only
//! (0600) like every file there: the token in hexadecimal and the listening
//! address, on one line each, under the names of
//! [`noetaxis_protocol::local`].
//! Being able to read the token file is the credential: the state directory
//! is 0700 and belongs to the user who runs the daemon.
//!
//! A presented token is compared with [`LocalToken::verify`] in constant time.
//! The token has no `Display` and its `Debug` is redacted, so it reaches no
//! output, log line, event or error by formatting; the only place it is
//! written is the token file.
//! It is registered with the log's [`Redactor`] when it is minted, so a log
//! line that held it by accident would show `[REDACTED]` instead.
//!
//! A run with a remote listener also publishes that listener's address, for
//! `noetaxisd device token` to put in the enrollment payloads it prints,
//! in the owner-only file [`REMOTE_ADDRESS_FILE`]
//! ([`publish_remote_address`]); a run without one removes a file of that
//! name an earlier run left, so no payload names a listener that is gone.
//!
//! The token and the addresses hold for one run only, so a run that stops
//! gracefully [`withdraw`]s every file it published; a run that is killed
//! leaves them, and the next run replaces or removes them.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use noetaxis_protocol::local::{ADDRESS_FILE, TOKEN_FILE};
use noetaxis_protocol::remote::REMOTE_ADDRESS_FILE;
use subtle::ConstantTimeEq;

use crate::logging::Redactor;
use crate::state_dir::{self, StateDirError};

/// The number of random bytes of a local token: 256 bits.
pub const TOKEN_BYTES: usize = 32;

/// The suffix of the file a published file is written to before it is
/// renamed into place.
const STAGED_SUFFIX: &str = ".new";

/// Everything that can go wrong with local authentication.
#[derive(Debug, thiserror::Error)]
pub enum LocalAuthError {
    /// The operating system's random generator failed.
    #[error("cannot draw a local token from the operating system: {0}")]
    Random(getrandom::Error),

    /// A file of the state directory could not be created or given its mode.
    #[error(transparent)]
    StateDir(#[from] StateDirError),

    /// A published file could not be written or moved into place.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },
}

/// The secret a local client presents as `Authorization: Bearer <token>`.
///
/// Its text is [`TOKEN_BYTES`] random bytes in lowercase hexadecimal.
pub struct LocalToken(String);

impl LocalToken {
    /// Draws a new token from the operating system's random generator and
    /// registers it with `redactor`.
    pub fn mint(redactor: &Redactor) -> Result<Self, LocalAuthError> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut bytes = [0_u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(LocalAuthError::Random)?;
        let mut text = String::with_capacity(TOKEN_BYTES * 2);
        for byte in bytes {
            text.push(char::from(HEX[usize::from(byte >> 4)]));
            text.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        redactor.register(&text);
        Ok(Self(text))
    }

    /// Whether `presented` is this token, compared in constant time for
    /// tokens of the same length.
    pub fn verify(&self, presented: &str) -> bool {
        bool::from(self.0.as_bytes().ct_eq(presented.as_bytes()))
    }
}

impl fmt::Debug for LocalToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalToken(<redacted>)")
    }
}

/// Writes `token` to [`TOKEN_FILE`] and `address` to [`ADDRESS_FILE`] in
/// `state_dir`, each owner-only and on one line, replacing the files of an
/// earlier run.
///
/// Each file is written in full to a staged file and renamed into place, so
/// a client never reads half of one.
pub fn publish(
    state_dir: &Path,
    address: SocketAddr,
    token: &LocalToken,
) -> Result<(), LocalAuthError> {
    write_private(&state_dir.join(TOKEN_FILE), &token.0)?;
    write_private(&state_dir.join(ADDRESS_FILE), &address.to_string())
}

/// Writes `address`, the remote listener's address, to
/// [`REMOTE_ADDRESS_FILE`] in `state_dir`, owner-only and on one line, or,
/// for a run without a remote listener, removes that file if an earlier run
/// left it.
pub fn publish_remote_address(
    state_dir: &Path,
    address: Option<SocketAddr>,
) -> Result<(), LocalAuthError> {
    let path = state_dir.join(REMOTE_ADDRESS_FILE);
    match address {
        Some(address) => write_private(&path, &address.to_string()),
        None => remove(path),
    }
}

/// Removes the files [`publish`] and [`publish_remote_address`] wrote in
/// `state_dir`, once the daemon no longer listens; a file that is already
/// gone is not an error.
pub fn withdraw(state_dir: &Path) -> Result<(), LocalAuthError> {
    for name in [ADDRESS_FILE, TOKEN_FILE, REMOTE_ADDRESS_FILE] {
        remove(state_dir.join(name))?;
    }
    Ok(())
}

/// Removes the file `path`, if it exists.
fn remove(path: PathBuf) -> Result<(), LocalAuthError> {
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(LocalAuthError::Io {
            action: "remove",
            path,
            source,
        }),
    }
}

/// Writes `line` and a line ending to the owner-only file `path`.
fn write_private(path: &Path, line: &str) -> Result<(), LocalAuthError> {
    let mut staged = path.as_os_str().to_owned();
    staged.push(STAGED_SUFFIX);
    let staged = PathBuf::from(staged);
    let io_error = |action, path: &Path| {
        let path = path.to_path_buf();
        move |source| LocalAuthError::Io {
            action,
            path,
            source,
        }
    };
    // A staged file an earlier run left behind is emptied and reused.
    let mut file = state_dir::create_private_file(&staged)?;
    file.set_len(0)
        .map_err(io_error("empty the staged file", &staged))?;
    file.write_all(format!("{line}\n").as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(io_error("write", &staged))?;
    drop(file);
    fs::rename(&staged, path).map_err(io_error("move into place", path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minted_token_is_256_random_bits_in_lowercase_hex() {
        let token = LocalToken::mint(&Redactor::new()).unwrap();
        assert_eq!(token.0.len(), TOKEN_BYTES * 2);
        assert!(
            token
                .0
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
        assert_ne!(token.0, LocalToken::mint(&Redactor::new()).unwrap().0);
    }

    #[test]
    fn only_the_same_token_verifies() {
        let token = LocalToken::mint(&Redactor::new()).unwrap();
        let text = token.0.clone();
        assert!(token.verify(&text));
        let mut other = text.clone().into_bytes();
        other[0] = if other[0] == b'0' { b'1' } else { b'0' };
        assert!(!token.verify(&String::from_utf8(other).unwrap()));
        assert!(!token.verify(&text[1..]));
        assert!(!token.verify(&format!("{text}0")));
        assert!(!token.verify(""));
        assert!(!token.verify(&text.to_uppercase()));
    }

    #[test]
    fn the_debug_form_hides_the_token() {
        let token = LocalToken::mint(&Redactor::new()).unwrap();
        let debug = format!("{token:?}");
        assert_eq!(debug, "LocalToken(<redacted>)");
        assert!(!debug.contains(&token.0));
    }

    #[test]
    fn a_minted_token_is_registered_with_the_redactor() {
        let redactor = Redactor::new();
        let token = LocalToken::mint(&redactor).unwrap();
        assert_eq!(
            redactor.redact(&format!("Bearer {}", token.0)),
            "Bearer [REDACTED]"
        );
    }
}
