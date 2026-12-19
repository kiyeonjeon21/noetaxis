//! The workspace and session commands of `noetaxisd`, and the lines it prints
//! for them and for what it reads back from the store.
//!
//! `noetaxisd run` reads one [`Command`] per line on its standard input, a
//! local pipe of the process that started it, and answers each with one
//! line ([`respond`]) after the store returned:
//!
//! ```text
//! workspace create <name>          ok <workspace-id> seq=<n>
//! workspace rename <id> <name>     ok <workspace-id> seq=<n>   (or: ok <id> unchanged)
//! session create <workspace-id>    ok <session-id> seq=<n>
//! session close <id>               ok <session-id> seq=<n>
//! anything that fails              error: <message>
//! ```
//!
//! `seq` is the sequence number of the event the command committed in its
//! workspace.
//! A blank line is not a command and gets no answer.
//! The administrative commands of `noetaxisd` build the same commands from
//! their arguments and print the same lines.
//!
//! What is read back is printed one record per line, IDs first and a name
//! last, so the line can be split on spaces:
//!
//! ```text
//! workspace <id> seq=<last-seq> name=<name>
//! session <id> <open|closed>
//! event <seq> <kind> <subject-id>
//! device <id> enrolled=<ms> revoked=<ms|-> terminal_input=<granted|none> name=<name>
//! ```
//!
//! A device line shows when the device enrolled and when it was revoked, in
//! Unix milliseconds, `-` while it is not, and whether it holds the
//! terminal input grant, `none` for a revoked device whatever its grant;
//! it never shows the device's secret or the digest the store keeps of it.
//! `noetaxisd device revoke` answers `ok <device-id>`, also for a device
//! revoked before, and so do `noetaxisd device grant-terminal-input` and
//! `revoke-terminal-input`, also for a device granted or not granted
//! before.
//! The lifetime `noetaxisd device token --ttl` takes is read by
//! [`parse_token_lifetime`], and the remote address its payload names is
//! [`payload_address`], which leaves out an unspecified address such as
//! `0.0.0.0` with a note on stderr ([`unspecified_address_note`]).
//!
//! A backslash or a control character in a name or a message is escaped, so
//! every record and every answer stays one line.

use std::fmt::{self, Display};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use crate::id::{IdError, SessionId, WorkspaceId};
use crate::store::{Committed, Device, Event, Session, Store, StoreError, Workspace};

/// How long an enrollment token is valid when `noetaxisd device token` is
/// not given a lifetime: 10 minutes.
pub const DEFAULT_TOKEN_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// The longest lifetime an enrollment token can be issued with: 24 hours.
pub const MAX_TOKEN_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// A command that changes the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Creates a workspace named `name`.
    CreateWorkspace {
        /// Its name.
        name: String,
    },
    /// Renames the workspace `id` to `name`.
    RenameWorkspace {
        /// The workspace.
        id: WorkspaceId,
        /// Its new name.
        name: String,
    },
    /// Creates an open session in the workspace `workspace_id`.
    CreateSession {
        /// The workspace.
        workspace_id: WorkspaceId,
    },
    /// Closes the open session `id`.
    CloseSession {
        /// The session.
        id: SessionId,
    },
}

/// Why a command line was not applied.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// The line names no known command.
    #[error(
        "unknown command `{}`; the commands are workspace create <name>, \
         workspace rename <id> <name>, session create <workspace-id> and session close <id>",
        escape(.0)
    )]
    Unknown(String),

    /// The command takes one ID and was given more.
    #[error("{command} takes one ID, not `{}`", escape(.text))]
    Trailing {
        /// The command.
        command: &'static str,
        /// What followed its ID.
        text: String,
    },

    /// An argument is not an ID of the expected kind.
    #[error(transparent)]
    Id(#[from] IdError),

    /// The store refused or failed the command.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What a command committed: the ID of the record it changed, the workspace
/// whose sequence the change belongs to, and the sequence number of its
/// event, `None` when it changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    /// The ID of the workspace or session.
    pub id: String,
    /// The workspace the record is or belongs to.
    pub workspace_id: WorkspaceId,
    /// The sequence number of the event the command committed.
    pub seq: Option<u64>,
}

impl Display for Ack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.seq {
            Some(seq) => write!(f, "ok {} seq={seq}", self.id),
            None => write!(f, "ok {} unchanged", self.id),
        }
    }
}

impl Command {
    /// The command spelled by `line`, without its line ending; `None` for a
    /// blank line.
    ///
    /// A name is the rest of the line after the words before it, spaces
    /// included.
    pub fn parse(line: &str) -> Result<Option<Self>, ControlError> {
        let line = line.trim_end_matches(['\n', '\r']).trim_start();
        if line.trim().is_empty() {
            return Ok(None);
        }
        let (noun, rest) = split_word(line);
        let (verb, rest) = split_word(rest);
        let command = match (noun, verb) {
            ("workspace", "create") => Self::CreateWorkspace {
                name: rest.to_owned(),
            },
            ("workspace", "rename") => {
                let (id, name) = split_word(rest);
                Self::RenameWorkspace {
                    id: WorkspaceId::parse(id)?,
                    name: name.to_owned(),
                }
            }
            ("session", "create") => Self::CreateSession {
                workspace_id: WorkspaceId::parse(single_id("session create", rest)?)?,
            },
            ("session", "close") => Self::CloseSession {
                id: SessionId::parse(single_id("session close", rest)?)?,
            },
            _ => return Err(ControlError::Unknown(line.to_owned())),
        };
        Ok(Some(command))
    }

    /// Applies the command to `store` in one write.
    pub fn apply(&self, store: &Store) -> Result<Ack, StoreError> {
        match self {
            Self::CreateWorkspace { name } => {
                let committed = store.create_workspace(name)?;
                let record = &committed.record;
                Ok(ack(record.id.as_str(), &record.id, &committed))
            }
            Self::RenameWorkspace { id, name } => {
                let committed = store.rename_workspace(id, name)?;
                let record = &committed.record;
                Ok(ack(record.id.as_str(), &record.id, &committed))
            }
            Self::CreateSession { workspace_id } => {
                let committed = store.create_session(workspace_id)?;
                let record = &committed.record;
                Ok(ack(record.id.as_str(), &record.workspace_id, &committed))
            }
            Self::CloseSession { id } => {
                let committed = store.close_session(id)?;
                let record = &committed.record;
                Ok(ack(record.id.as_str(), &record.workspace_id, &committed))
            }
        }
    }
}

/// The answer to the command line `line`, applied to `store`: its [`Ack`]
/// or an [`error_line`]; `None` for a blank line.
///
/// When the command committed an event, `committed` is called with the
/// event's workspace and sequence number after the commit and before the
/// answer is returned.
pub fn respond(
    store: &Store,
    line: &str,
    committed: impl FnOnce(&WorkspaceId, u64),
) -> Option<String> {
    let answer = match Command::parse(line) {
        Ok(None) => return None,
        Ok(Some(command)) => match command.apply(store) {
            Ok(ack) => {
                if let Some(seq) = ack.seq {
                    committed(&ack.workspace_id, seq);
                }
                ack.to_string()
            }
            Err(error) => error_line(&error),
        },
        Err(error) => error_line(&error),
    };
    Some(answer)
}

/// The line `noetaxisd run` prints once its state directory is locked, its
/// store is open and migrated, and its listener is bound to `address`, whose
/// address and local token files are written:
/// `noetaxisd ready listen=<HOST:PORT> state-dir=<DIR>`.
///
/// The state directory comes last, so a directory with spaces in its path
/// stays the rest of the line.
pub fn readiness_line(address: SocketAddr, state_dir: &Path) -> String {
    format!(
        "noetaxisd ready listen={address} state-dir={}",
        state_dir.display()
    )
}

/// The line `noetaxisd run` prints right before its readiness line when it
/// has a remote listener, bound to `address`, whose address file is
/// written and whose certificate has the fingerprint `fingerprint`:
/// `noetaxisd remote listen=<HOST:PORT> fingerprint=<SHA256>`.
///
/// The fingerprint is not a secret: it is what an enrolling device pins.
pub fn remote_line(address: SocketAddr, fingerprint: &str) -> String {
    format!("noetaxisd remote listen={address} fingerprint={fingerprint}")
}

/// The address the enrollment payload names for the remote listener bound
/// to `address`: `address` itself, or `None` when its host is unspecified
/// (`0.0.0.0`, `[::]`).
///
/// An unspecified address means every interface of the daemon's machine
/// and names no host another machine can reach: a device that connected to
/// it would reach itself. The device then gives the address with
/// `noetaxis daemon enroll --address`.
pub fn payload_address(address: SocketAddr) -> Option<String> {
    if address.ip().to_canonical().is_unspecified() {
        None
    } else {
        Some(address.to_string())
    }
}

/// The note `noetaxisd device token` writes on stderr when the remote
/// listener is bound to the unspecified `address`, which the payload
/// leaves out ([`payload_address`]).
pub fn unspecified_address_note(address: SocketAddr) -> String {
    format!(
        "note: the remote listener listens on {address}, which names no host another machine \
         can reach, so the payload names no address; enroll with noetaxis daemon enroll \
         --address <HOST>:{} and a host of this machine the device reaches",
        address.port()
    )
}

/// `error: <message>`, on one line.
pub fn error_line(error: &dyn Display) -> String {
    format!("error: {}", escape(&error.to_string()))
}

/// `workspace <id> seq=<last-seq> name=<name>`.
pub fn workspace_line(workspace: &Workspace) -> String {
    format!(
        "workspace {} seq={} name={}",
        workspace.id,
        workspace.last_seq,
        escape(&workspace.name)
    )
}

/// `session <id> <open|closed>`.
pub fn session_line(session: &Session) -> String {
    format!("session {} {}", session.id, session.state)
}

/// `event <seq> <kind> <subject-id>`.
pub fn event_line(event: &Event) -> String {
    format!("event {} {} {}", event.seq, event.kind, event.subject_id)
}

/// `device <id> enrolled=<ms> revoked=<ms|-> terminal_input=<granted|none>
/// name=<name>`.
///
/// The name comes last, as it is the one free text of the line; a revoked
/// device shows `terminal_input=none`, as it holds no grant.
pub fn device_line(device: &Device) -> String {
    let revoked = device
        .revoked_at
        .map_or_else(|| "-".to_owned(), |at| at.to_string());
    let terminal_input = if device.holds_terminal_input() {
        "granted"
    } else {
        "none"
    };
    format!(
        "device {} enrolled={} revoked={revoked} terminal_input={terminal_input} name={}",
        device.id,
        device.enrolled_at,
        escape(&device.name)
    )
}

/// `ok <device-id>`, the answer to revoking `device`, to granting it
/// terminal input and to revoking that grant.
pub fn device_ack_line(device: &Device) -> String {
    format!("ok {}", device.id)
}

/// The enrollment token lifetime `text` spells: a whole number of seconds,
/// alone or followed by `s`, or of minutes or hours, followed by `m` or `h`.
///
/// Zero and anything above [`MAX_TOKEN_LIFETIME`] are refused.
pub fn parse_token_lifetime(text: &str) -> Result<Duration, String> {
    let expected = || {
        format!(
            "`{}` is not a lifetime; give a whole number of seconds, such as 90 or 90s, \
             or of minutes or hours, such as 10m or 2h",
            escape(text)
        )
    };
    let (number, unit) = match text.char_indices().last() {
        Some((index, unit @ ('s' | 'm' | 'h'))) => (&text[..index], unit),
        _ => (text, 's'),
    };
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(expected());
    }
    let count: u64 = number.parse().map_err(|_| expected())?;
    let seconds = match unit {
        'm' => count.checked_mul(60),
        'h' => count.checked_mul(60 * 60),
        _ => Some(count),
    };
    let too_long = || {
        format!(
            "an enrollment token lives at most {} hours",
            MAX_TOKEN_LIFETIME.as_secs() / 3600
        )
    };
    match seconds.map(Duration::from_secs) {
        Some(Duration::ZERO) => Err("an enrollment token needs a lifetime above zero".to_owned()),
        Some(lifetime) if lifetime <= MAX_TOKEN_LIFETIME => Ok(lifetime),
        _ => Err(too_long()),
    }
}

fn ack<T>(id: &str, workspace_id: &WorkspaceId, committed: &Committed<T>) -> Ack {
    Ack {
        id: id.to_owned(),
        workspace_id: workspace_id.clone(),
        seq: committed.event.as_ref().map(|event| event.seq),
    }
}

/// The first word of `text` and the rest after the space that ends it.
fn split_word(text: &str) -> (&str, &str) {
    text.split_once(' ').unwrap_or((text, ""))
}

/// The one ID that `rest` holds, without surrounding spaces.
fn single_id<'a>(command: &'static str, rest: &'a str) -> Result<&'a str, ControlError> {
    let (id, trailing) = split_word(rest.trim());
    if !trailing.is_empty() {
        return Err(ControlError::Trailing {
            command,
            text: trailing.to_owned(),
        });
    }
    Ok(id)
}

/// `text` with every backslash doubled and every control character
/// escaped, so it fits on one line.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character == '\\' {
            escaped.push_str("\\\\");
        } else if character.is_control() {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::DeviceId;

    #[test]
    fn command_lines_parse_with_names_kept_whole() {
        let workspace = WorkspaceId::mint().unwrap();
        let session = SessionId::mint().unwrap();
        assert_eq!(
            Command::parse("workspace create  Two  words \r\n").unwrap(),
            Some(Command::CreateWorkspace {
                name: " Two  words ".to_owned()
            })
        );
        assert_eq!(
            Command::parse(&format!("workspace rename {workspace} New name")).unwrap(),
            Some(Command::RenameWorkspace {
                id: workspace.clone(),
                name: "New name".to_owned()
            })
        );
        assert_eq!(
            Command::parse(&format!("session create {workspace}\n")).unwrap(),
            Some(Command::CreateSession {
                workspace_id: workspace.clone()
            })
        );
        assert_eq!(
            Command::parse(&format!("  session close {session} ")).unwrap(),
            Some(Command::CloseSession { id: session })
        );
        assert_eq!(Command::parse(" \r\n").unwrap(), None);
    }

    #[test]
    fn bad_command_lines_are_errors_on_one_line() {
        let workspace = WorkspaceId::mint().unwrap();
        for line in [
            "workspace delete x",
            "session",
            &format!("session create {workspace} extra"),
            "session close ws_0000000000000000000000000",
            "workspace rename nope name",
        ] {
            let error = Command::parse(line).unwrap_err();
            let line = error_line(&error);
            assert!(line.starts_with("error: "), "{line}");
            assert!(!line.contains('\n'), "{line}");
        }
    }

    #[test]
    fn acks_and_records_print_as_documented() {
        let workspace_id = WorkspaceId::mint().unwrap();
        let ack = Ack {
            id: "ws_x".to_owned(),
            workspace_id: workspace_id.clone(),
            seq: Some(3),
        };
        assert_eq!(ack.to_string(), "ok ws_x seq=3");
        let ack = Ack {
            id: "ws_x".to_owned(),
            workspace_id,
            seq: None,
        };
        assert_eq!(ack.to_string(), "ok ws_x unchanged");
        assert_eq!(escape("a\\b\nc\td"), "a\\\\b\\nc\\td");
        assert_eq!(error_line(&"two\nlines"), "error: two\\nlines".to_owned());
        assert_eq!(
            readiness_line("127.0.0.1:4100".parse().unwrap(), Path::new("/x/y z")),
            "noetaxisd ready listen=127.0.0.1:4100 state-dir=/x/y z"
        );
        assert_eq!(
            remote_line("[::1]:7443".parse().unwrap(), "ab01"),
            "noetaxisd remote listen=[::1]:7443 fingerprint=ab01"
        );
    }

    #[test]
    fn an_unspecified_remote_address_is_left_out_of_the_payload() {
        for address in ["127.0.0.1:7443", "[::1]:7443", "192.168.1.20:7443"] {
            assert_eq!(
                payload_address(address.parse().unwrap()).as_deref(),
                Some(address)
            );
        }
        for address in ["0.0.0.0:7443", "[::]:7443", "[::ffff:0.0.0.0]:7443"] {
            let address: SocketAddr = address.parse().unwrap();
            assert_eq!(payload_address(address), None, "{address}");
            let note = unspecified_address_note(address);
            assert!(note.starts_with("note: "), "{note}");
            assert!(note.contains(&address.to_string()), "{note}");
            assert!(note.contains("--address <HOST>:7443"), "{note}");
            assert!(!note.contains('\n'), "{note}");
        }
    }

    #[test]
    fn device_lines_print_as_documented() {
        let id = DeviceId::mint().unwrap();
        let mut device = Device {
            id: id.clone(),
            name: "Studio\nMac".to_owned(),
            enrolled_at: 1_700_000_000_000,
            revoked_at: None,
            terminal_input_granted_at: None,
        };
        assert_eq!(
            device_line(&device),
            format!(
                "device {id} enrolled=1700000000000 revoked=- terminal_input=none \
                 name=Studio\\nMac"
            )
        );
        device.terminal_input_granted_at = Some(1_700_000_000_200);
        assert_eq!(
            device_line(&device),
            format!(
                "device {id} enrolled=1700000000000 revoked=- terminal_input=granted \
                 name=Studio\\nMac"
            )
        );
        // A revoked device holds no grant, whatever its record says.
        device.revoked_at = Some(1_700_000_000_500);
        assert_eq!(
            device_line(&device),
            format!(
                "device {id} enrolled=1700000000000 revoked=1700000000500 terminal_input=none \
                 name=Studio\\nMac"
            )
        );
        assert_eq!(device_ack_line(&device), format!("ok {id}"));
    }

    #[test]
    fn token_lifetimes_parse_in_seconds_minutes_and_hours() {
        for (text, seconds) in [
            ("1", 1),
            ("90", 90),
            ("90s", 90),
            ("10m", 600),
            ("2h", 7200),
            ("24h", 86_400),
            ("1440m", 86_400),
            ("86400", 86_400),
        ] {
            assert_eq!(
                parse_token_lifetime(text),
                Ok(Duration::from_secs(seconds)),
                "{text}"
            );
        }
        assert_eq!(
            parse_token_lifetime(&DEFAULT_TOKEN_LIFETIME.as_secs().to_string()),
            Ok(DEFAULT_TOKEN_LIFETIME)
        );
        for refused in [
            "",
            "s",
            "0",
            "0s",
            "0h",
            "86401",
            "25h",
            "-5",
            "+5",
            "1.5h",
            "5d",
            "5 m",
            " 5",
            "99999999999999999999",
            "18446744073709551615h",
        ] {
            assert!(parse_token_lifetime(refused).is_err(), "{refused}");
        }
        assert!(
            parse_token_lifetime("0")
                .unwrap_err()
                .contains("above zero")
        );
        assert!(
            parse_token_lifetime("25h")
                .unwrap_err()
                .contains("24 hours")
        );
    }
}
