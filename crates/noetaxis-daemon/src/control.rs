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
//! ```
//!
//! A backslash or a control character in a name or a message is escaped, so
//! every record and every answer stays one line.

use std::fmt::{self, Display};
use std::path::Path;

use crate::id::{IdError, SessionId, WorkspaceId};
use crate::store::{Committed, Event, Session, Store, StoreError, Workspace};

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

/// What a command committed: the ID of the record it changed and the
/// sequence number of its event, `None` when it changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    /// The ID of the workspace or session.
    pub id: String,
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
                Ok(ack(committed.record.id.as_str(), &committed))
            }
            Self::RenameWorkspace { id, name } => {
                let committed = store.rename_workspace(id, name)?;
                Ok(ack(committed.record.id.as_str(), &committed))
            }
            Self::CreateSession { workspace_id } => {
                let committed = store.create_session(workspace_id)?;
                Ok(ack(committed.record.id.as_str(), &committed))
            }
            Self::CloseSession { id } => {
                let committed = store.close_session(id)?;
                Ok(ack(committed.record.id.as_str(), &committed))
            }
        }
    }
}

/// The answer to the command line `line`, applied to `store`: its [`Ack`]
/// or an [`error_line`]; `None` for a blank line.
pub fn respond(store: &Store, line: &str) -> Option<String> {
    let answer = match Command::parse(line) {
        Ok(None) => return None,
        Ok(Some(command)) => match command.apply(store) {
            Ok(ack) => ack.to_string(),
            Err(error) => error_line(&error),
        },
        Err(error) => error_line(&error),
    };
    Some(answer)
}

/// The line `noetaxisd run` prints once its state directory is locked and
/// its store is open and migrated.
pub fn readiness_line(state_dir: &Path) -> String {
    format!("noetaxisd ready state-dir={}", state_dir.display())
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

fn ack<T>(id: &str, committed: &Committed<T>) -> Ack {
    Ack {
        id: id.to_owned(),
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
        let ack = Ack {
            id: "ws_x".to_owned(),
            seq: Some(3),
        };
        assert_eq!(ack.to_string(), "ok ws_x seq=3");
        let ack = Ack {
            id: "ws_x".to_owned(),
            seq: None,
        };
        assert_eq!(ack.to_string(), "ok ws_x unchanged");
        assert_eq!(escape("a\\b\nc\td"), "a\\\\b\\nc\\td");
        assert_eq!(error_line(&"two\nlines"), "error: two\\nlines".to_owned());
        assert_eq!(
            readiness_line(Path::new("/x/y")),
            "noetaxisd ready state-dir=/x/y"
        );
    }
}
