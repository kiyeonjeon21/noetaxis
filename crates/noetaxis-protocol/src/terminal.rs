//! Terminal blocks: a process on a pseudo-terminal that the daemon runs and
//! keeps running whether or not any client is attached.
//!
//! A client creates a terminal in a session with [`CreateTerminalRequest`];
//! the terminal's ID is the `blk_` ID of its block, of type `terminal`.
//! Its [`Terminal`] record holds the command, the names of the environment
//! variables it was given, never their values, its [`TerminalSize`], its
//! [`TerminalState`] and, once it left `running`, its [`TerminalExitStatus`]
//! and [`TerminalExitReason`].
//!
//! Every byte the process writes to the terminal has an output offset, its
//! position in the terminal's output from 0.
//! A [`TerminalSnapshotResponse`] holds the screen as a cell grid,
//! [`TerminalScreen`], together with the `output_offset` of the last byte it
//! reflects, so a client that follows the output stream from that offset
//! sees every later byte once, with no gap and no duplicate.
//!
//! The output stream of a terminal is a WebSocket: the client sends
//! [`TerminalClientMessage::Follow`] with the offset to start from, the daemon
//! answers with [`TerminalServerMessage::Following`] and sends the bytes as
//! binary frames, each an [`OutputFrame`]: the start offset as 8 bytes
//! big-endian, then the bytes ([`encode_output_frame`],
//! [`OutputFrame::decode`]).
//! Control messages are JSON text frames.
//!
//! Input travels in JSON as standard base64 ([`base64_encode`],
//! [`base64_decode`]), since a keystroke need not be UTF-8.
//!
//! Compatibility: a state, exit reason or signal this crate does not know
//! keeps its text as `Unknown`, an exit status or color of a kind it does
//! not know reads as `Unknown`, and a stream message of a type it does not
//! know parses as `Unknown`, which a client skips.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::error::ErrorBody;
use crate::version::ProtocolVersion;

/// The value of `TERM` in the environment of every terminal's process.
pub const TERM_VALUE: &str = "xterm-256color";

/// The most bytes of one input request, after base64 decoding.
pub const MAX_TERMINAL_INPUT_BYTES: usize = 65_536;

/// The most rows of history a snapshot answers; a greater
/// [`TERMINAL_SCROLLBACK_PARAM`](crate::local::TERMINAL_SCROLLBACK_PARAM) is
/// lowered to it.
pub const MAX_SNAPSHOT_SCROLLBACK_ROWS: u64 = 10_000;

/// Where a terminal stands.
///
/// A terminal is created `running` and leaves it once, to `exited` or
/// `interrupted`, and never leaves the state it moved to.
/// A state this crate does not know, sent by a newer daemon, deserializes to
/// [`TerminalState::Unknown`] with its text kept.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum TerminalState {
    /// The process runs.
    Running,
    /// The process ended by itself or by a signal, and was reaped.
    Exited,
    /// A stop of the daemon ended the terminal; nothing restarts it.
    Interrupted,
    /// A state this crate does not know.
    Unknown(String),
}

impl TerminalState {
    /// Every state this crate knows, in declaration order.
    pub const KNOWN: [Self; 3] = [Self::Running, Self::Exited, Self::Interrupted];

    /// The state as it is written on the wire, the same text as the
    /// `lifecycle` of the terminal's block.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Interrupted => "interrupted",
            Self::Unknown(text) => text,
        }
    }

    /// The state written on the wire as `text`, or [`TerminalState::Unknown`].
    pub fn parse(text: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|state| state.as_str() == text)
            .unwrap_or_else(|| Self::Unknown(text.to_owned()))
    }

    /// Whether this crate knows the state.
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }

    /// Whether the terminal left `running` for good: `exited` or
    /// `interrupted`.
    pub fn is_ended(&self) -> bool {
        matches!(self, Self::Exited | Self::Interrupted)
    }
}

impl From<String> for TerminalState {
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<TerminalState> for String {
    fn from(state: TerminalState) -> Self {
        match state {
            TerminalState::Unknown(text) => text,
            known => known.as_str().to_owned(),
        }
    }
}

impl fmt::Display for TerminalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a terminal's process ended, tagged by `kind`.
///
/// A kind this crate does not know, sent by a newer daemon, deserializes to
/// [`TerminalExitStatus::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalExitStatus {
    /// It exited with this code.
    Code {
        /// The exit code.
        code: i32,
    },
    /// A signal ended it.
    Signal {
        /// The signal's number on the daemon's platform, such as 9 for
        /// `SIGKILL`.
        signal: i32,
    },
    /// A kind this crate does not know.
    #[serde(other)]
    Unknown,
}

/// Why a terminal left `running`.
///
/// A reason this crate does not know, sent by a newer daemon, deserializes
/// to [`TerminalExitReason::Unknown`] with its text kept.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum TerminalExitReason {
    /// The process ended by itself or by a signal a client sent; the
    /// terminal is `exited`.
    ProcessExited,
    /// A graceful stop of the daemon killed and reaped the process; the
    /// terminal is `interrupted`.
    DaemonShutdown,
    /// The daemon found the terminal still recorded `running` when it
    /// started, after a stop that could not record it, such as `kill -9`;
    /// the terminal is `interrupted`.
    DaemonRestart,
    /// A reason this crate does not know.
    Unknown(String),
}

impl TerminalExitReason {
    /// Every reason this crate knows, in declaration order.
    pub const KNOWN: [Self; 3] = [
        Self::ProcessExited,
        Self::DaemonShutdown,
        Self::DaemonRestart,
    ];

    /// The reason as it is written on the wire.
    pub fn as_str(&self) -> &str {
        match self {
            Self::ProcessExited => "process_exited",
            Self::DaemonShutdown => "daemon_shutdown",
            Self::DaemonRestart => "daemon_restart",
            Self::Unknown(text) => text,
        }
    }

    /// The reason written on the wire as `text`, or
    /// [`TerminalExitReason::Unknown`].
    pub fn parse(text: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|reason| reason.as_str() == text)
            .unwrap_or_else(|| Self::Unknown(text.to_owned()))
    }
}

impl From<String> for TerminalExitReason {
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<TerminalExitReason> for String {
    fn from(reason: TerminalExitReason) -> Self {
        match reason {
            TerminalExitReason::Unknown(text) => text,
            known => known.as_str().to_owned(),
        }
    }
}

impl fmt::Display for TerminalExitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A signal a client sends to a terminal's process.
///
/// A name this crate does not know deserializes to
/// [`TerminalSignal::Unknown`] with its text kept; the daemon refuses it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum TerminalSignal {
    /// `SIGINT`, what Ctrl-C sends.
    Interrupt,
    /// `SIGTERM`.
    Terminate,
    /// `SIGHUP`.
    Hangup,
    /// `SIGKILL`, which the process cannot catch.
    Kill,
    /// A name this crate does not know.
    Unknown(String),
}

impl TerminalSignal {
    /// Every signal this crate knows, in declaration order.
    pub const KNOWN: [Self; 4] = [Self::Interrupt, Self::Terminate, Self::Hangup, Self::Kill];

    /// The signal's name as it is written on the wire.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Interrupt => "interrupt",
            Self::Terminate => "terminate",
            Self::Hangup => "hangup",
            Self::Kill => "kill",
            Self::Unknown(text) => text,
        }
    }

    /// The signal named `text` on the wire, or [`TerminalSignal::Unknown`].
    pub fn parse(text: &str) -> Self {
        Self::KNOWN
            .into_iter()
            .find(|signal| signal.as_str() == text)
            .unwrap_or_else(|| Self::Unknown(text.to_owned()))
    }

    /// Whether this crate knows the signal.
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

impl From<String> for TerminalSignal {
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<TerminalSignal> for String {
    fn from(signal: TerminalSignal) -> Self {
        match signal {
            TerminalSignal::Unknown(text) => text,
            known => known.as_str().to_owned(),
        }
    }
}

impl fmt::Display for TerminalSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The size of a terminal, in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalSize {
    /// Rows, from 1 to [`TerminalSize::MAX_ROWS`].
    pub rows: u16,
    /// Columns, from 1 to [`TerminalSize::MAX_COLS`].
    pub cols: u16,
}

impl TerminalSize {
    /// The size of a terminal whose creation names none.
    pub const DEFAULT: Self = Self { rows: 24, cols: 80 };

    /// The most rows of a terminal.
    pub const MAX_ROWS: u16 = 500;

    /// The most columns of a terminal.
    pub const MAX_COLS: u16 = 1000;

    /// Whether the size is one the daemon accepts: at least one row and one
    /// column, and at most [`TerminalSize::MAX_ROWS`] and
    /// [`TerminalSize::MAX_COLS`].
    pub fn is_valid(self) -> bool {
        (1..=Self::MAX_ROWS).contains(&self.rows) && (1..=Self::MAX_COLS).contains(&self.cols)
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What a terminal no longer retains, the record of its bounded scrollback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalDrop {
    /// How many output bytes, from offset 0, the daemon no longer holds for
    /// replay: the output stream can be followed from this offset on, and
    /// an older offset is answered with `resnapshot_required`.
    pub dropped_output_bytes: u64,
    /// How many rows of history above the screen the terminal holds now,
    /// within its scrollback cap; older rows were dropped.
    pub scrollback_rows: u64,
}

/// A terminal block: a process on a pseudo-terminal that the daemon runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terminal {
    /// Its ID, the `blk_` ID of its block.
    pub id: String,
    /// The workspace it belongs to.
    pub workspace_id: String,
    /// The session it was created in.
    pub session_id: String,
    /// The program it runs.
    pub command: String,
    /// The program's arguments.
    pub args: Vec<String>,
    /// The absolute directory the program started in.
    pub working_directory: String,
    /// The names of the environment variables the program was given besides
    /// `TERM`, in the order of the request; never their values.
    pub env_names: Vec<String>,
    /// Its size, the last one a client set.
    pub size: TerminalSize,
    /// Where it stands.
    pub state: TerminalState,
    /// How the process ended; null while it runs, and for a terminal whose
    /// end the daemon did not see.
    #[serde(default)]
    pub exit_status: Option<TerminalExitStatus>,
    /// Why it left `running`; null while it runs.
    #[serde(default)]
    pub exit_reason: Option<TerminalExitReason>,
    /// The most bytes of history the terminal keeps, in the emulator and
    /// for replay.
    pub scrollback_max_bytes: u64,
    /// What it no longer retains.
    pub dropped: TerminalDrop,
    /// How many bytes the process wrote so far: the offset the next byte
    /// will have.
    pub output_offset: u64,
    /// The output offset of the screen the daemon last persisted in its
    /// state directory; null before the first.
    #[serde(default)]
    pub persisted_offset: Option<u64>,
    /// When it was created.
    pub created_at: i64,
    /// When its record last changed.
    pub updated_at: i64,
    /// When it left `running`; null while it runs.
    #[serde(default)]
    pub ended_at: Option<i64>,
}

/// An environment variable a terminal's process is given.
///
/// Its `Debug` shows the name only, so a value never reaches a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalEnvVar {
    /// Its name: not empty, without `=` or a NUL character.
    pub name: String,
    /// Its value, without a NUL character; absent, the daemon gives the
    /// value of its own environment, or leaves the variable out when it has
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl TerminalEnvVar {
    /// Whether `name` can name an environment variable: not empty, without
    /// `=` or a NUL character.
    pub fn is_valid_name(name: &str) -> bool {
        !name.is_empty() && !name.contains(['=', '\0'])
    }
}

impl fmt::Debug for TerminalEnvVar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalEnvVar")
            .field("name", &self.name)
            .field("value", &self.value.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// The body of creating a terminal in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTerminalRequest {
    /// The program to run: an absolute path, or a name the daemon looks up
    /// on `PATH`.
    pub command: String,
    /// Its arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// The absolute directory to start it in; absent, the home directory of
    /// the user the daemon runs as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    /// The environment variables it is given, its whole environment besides
    /// `TERM`; the daemon's own environment reaches it only through a
    /// variable named here without a value.
    #[serde(default)]
    pub env: Vec<TerminalEnvVar>,
    /// Its size; absent, [`TerminalSize::DEFAULT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<TerminalSize>,
    /// The most bytes of history it keeps; absent or above the daemon's
    /// cap, the daemon's cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback_max_bytes: Option<u64>,
}

/// The answer to creating a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTerminalResponse {
    /// The new terminal, `running`.
    pub terminal: Terminal,
    /// The sequence number of its block's `block.created` event.
    pub seq: u64,
}

/// The answer to showing a terminal: its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowTerminalResponse {
    /// The terminal as it stands.
    pub terminal: Terminal,
}

/// The body of sending input to a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInputRequest {
    /// The bytes to write to the terminal, as the keyboard would, in
    /// standard base64 with padding; 1 to [`MAX_TERMINAL_INPUT_BYTES`]
    /// bytes once decoded.
    pub data: String,
}

impl TerminalInputRequest {
    /// The request that writes `bytes`.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            data: base64_encode(bytes),
        }
    }

    /// The bytes the request writes.
    pub fn bytes(&self) -> Result<Vec<u8>, InvalidBase64> {
        base64_decode(&self.data)
    }
}

/// The answer to sending input to a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInputResponse {
    /// The terminal.
    pub terminal_id: String,
    /// How many bytes were written to it, all of the request's.
    pub written: u64,
}

/// The body of resizing a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizeTerminalRequest {
    /// The new size.
    pub size: TerminalSize,
}

/// The answer to resizing a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizeTerminalResponse {
    /// The terminal after the resize.
    pub terminal: Terminal,
    /// The sequence number of its `terminal.resized` event; null when the
    /// terminal already had the size and nothing changed.
    #[serde(default)]
    pub seq: Option<u64>,
}

/// The body of sending a signal to a terminal's process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalTerminalRequest {
    /// The signal.
    pub signal: TerminalSignal,
}

/// The answer to sending a signal to a terminal's process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalTerminalResponse {
    /// The terminal right after the signal was sent; its end, if the
    /// signal ends it, arrives as its `terminal.exited` event.
    pub terminal: Terminal,
}

/// A color of a cell's style, tagged by `kind`.
///
/// A kind this crate does not know, sent by a newer daemon, deserializes to
/// [`TerminalColor::Unknown`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalColor {
    /// The terminal's default color.
    #[default]
    Default,
    /// An entry of the 256-color palette.
    Palette {
        /// The entry, 0 to 255.
        index: u8,
    },
    /// A direct color.
    Rgb {
        /// Red.
        r: u8,
        /// Green.
        g: u8,
        /// Blue.
        b: u8,
    },
    /// A kind this crate does not know.
    #[serde(other)]
    Unknown,
}

impl TerminalColor {
    /// Whether it is the default color, which the wire leaves out.
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}

/// Whether `value` is false, which the wire leaves out.
fn is_false(value: &bool) -> bool {
    !*value
}

/// The style of a cell; every field left out is the default color or false.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalCellStyle {
    /// The foreground color.
    #[serde(default, skip_serializing_if = "TerminalColor::is_default")]
    pub fg: TerminalColor,
    /// The background color.
    #[serde(default, skip_serializing_if = "TerminalColor::is_default")]
    pub bg: TerminalColor,
    /// Bold.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    /// Italic.
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    /// Faint.
    #[serde(default, skip_serializing_if = "is_false")]
    pub faint: bool,
    /// Foreground and background swapped.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverse: bool,
    /// Underlined, in any underline style.
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    /// Struck through.
    #[serde(default, skip_serializing_if = "is_false")]
    pub strikethrough: bool,
}

impl TerminalCellStyle {
    /// Whether it is the default style, which the wire leaves out.
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }
}

/// One cell of a screen; an empty object, `{}`, is a cell with no text in
/// the default style.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalCell {
    /// The cell's grapheme cluster; empty or left out for a cell with no
    /// text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The cell's style; left out when it is the default.
    #[serde(default, skip_serializing_if = "TerminalCellStyle::is_plain")]
    pub style: TerminalCellStyle,
}

/// A cursor position, from zero at the top left.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalCursor {
    /// The row.
    pub row: u16,
    /// The column.
    pub col: u16,
}

/// What a terminal shows: its size, whether the alternate screen is active,
/// the cursor, and the text and style of every cell of the active area.
///
/// Two screens are equal when a person would see the same terminal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalScreen {
    /// Rows.
    pub rows: u16,
    /// Columns.
    pub cols: u16,
    /// Whether the alternate screen, the one full-screen programs draw on,
    /// is active.
    pub alternate: bool,
    /// Where the cursor is.
    pub cursor: TerminalCursor,
    /// Every cell of the active area, `rows` rows from the top, each of
    /// `cols` cells from the left.
    pub cells: Vec<Vec<TerminalCell>>,
}

/// The answer to a terminal's snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshotResponse {
    /// The terminal.
    pub terminal_id: String,
    /// Where the terminal stood when the snapshot was taken.
    pub state: TerminalState,
    /// The output offset the screen reflects: every byte before it and none
    /// from it on. Following the output stream from it continues the screen
    /// with no gap and no duplicate.
    pub output_offset: u64,
    /// The screen.
    pub screen: TerminalScreen,
    /// The text of the rows of history above the screen, oldest first, at
    /// most as many as asked for with
    /// [`TERMINAL_SCROLLBACK_PARAM`](crate::local::TERMINAL_SCROLLBACK_PARAM);
    /// left out when none were asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback: Option<Vec<String>>,
}

/// The body of following a terminal's output: the first message a client
/// sends on the output stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    /// The versions the client speaks, negotiated as over HTTP.
    pub versions: Vec<ProtocolVersion>,
    /// The output offset to start from, usually a snapshot's
    /// `output_offset`; the daemon sends the bytes from it on.
    pub from: u64,
}

/// A message a client sends on a terminal's output stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalClientMessage {
    /// Starts the stream from an output offset.
    Follow(Follow),
    /// A message type this crate does not know.
    #[serde(other)]
    Unknown,
}

/// The daemon's acknowledgement of a follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Following {
    /// The negotiated version.
    pub version: ProtocolVersion,
    /// The offset the stream starts from, as asked.
    pub from: u64,
    /// The terminal's output offset when the follow was accepted: the bytes
    /// up to it are replayed, the later ones are live.
    pub output_offset: u64,
}

/// The answer to an offset the daemon cannot continue from: the client has
/// to take a new snapshot and follow from its `output_offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalResnapshotRequired {
    /// The lowest output offset the daemon still holds for replay.
    pub first_available_offset: u64,
    /// The terminal's output offset.
    pub output_offset: u64,
}

/// The end of a terminal's output: the terminal left `running` and every
/// byte up to `output_offset` was sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalEnded {
    /// Where the terminal stands, `exited` or `interrupted`.
    pub state: TerminalState,
    /// How the process ended, when the daemon saw it end.
    #[serde(default)]
    pub exit_status: Option<TerminalExitStatus>,
    /// Why the terminal left `running`.
    #[serde(default)]
    pub exit_reason: Option<TerminalExitReason>,
    /// The terminal's final output offset.
    pub output_offset: u64,
}

/// A JSON message the daemon sends on a terminal's output stream; the output
/// bytes come in binary frames instead ([`OutputFrame`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalServerMessage {
    /// The follow was accepted; output frames follow.
    Following(Following),
    /// The daemon cannot continue from the offset, or the client did not
    /// keep up; the stream closes next.
    ResnapshotRequired(TerminalResnapshotRequired),
    /// The terminal ended after the last output frame; the stream closes
    /// next.
    Ended(TerminalEnded),
    /// The follow was refused, or the stream failed; the stream closes next.
    Error(ErrorBody),
    /// A message type this crate does not know; a client skips it.
    #[serde(other)]
    Unknown,
}

/// The length of an output frame's header, the start offset.
pub const OUTPUT_FRAME_HEADER_LEN: usize = 8;

/// One binary frame of a terminal's output stream: the output offset of its
/// first byte, as 8 bytes big-endian, then the bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputFrame<'a> {
    /// The output offset of the first byte.
    pub start: u64,
    /// The bytes.
    pub bytes: &'a [u8],
}

/// A binary frame shorter than its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("an output frame holds {len} bytes, fewer than its 8-byte offset")]
pub struct InvalidOutputFrame {
    /// The frame's length.
    pub len: usize,
}

impl<'a> OutputFrame<'a> {
    /// The frame `frame` holds.
    pub fn decode(frame: &'a [u8]) -> Result<Self, InvalidOutputFrame> {
        let invalid = InvalidOutputFrame { len: frame.len() };
        let (header, bytes) = frame
            .split_first_chunk::<OUTPUT_FRAME_HEADER_LEN>()
            .ok_or(invalid)?;
        Ok(Self {
            start: u64::from_be_bytes(*header),
            bytes,
        })
    }

    /// The output offset right after the frame's last byte.
    pub fn end(&self) -> u64 {
        self.start.saturating_add(self.bytes.len() as u64)
    }
}

/// The binary frame of `bytes` whose first byte has the output offset
/// `start`.
pub fn encode_output_frame(start: u64, bytes: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(OUTPUT_FRAME_HEADER_LEN + bytes.len());
    frame.extend_from_slice(&start.to_be_bytes());
    frame.extend_from_slice(bytes);
    frame
}

/// The alphabet of standard base64 (RFC 4648, section 4).
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// A text that is not standard base64 with padding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the data is not standard base64 with padding")]
pub struct InvalidBase64;

/// `bytes` in standard base64 with padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |group, (index, byte)| {
                group | (u32::from(*byte) << (16 - 8 * index))
            });
        for index in 0..4 {
            if index <= chunk.len() {
                let sextet = (group >> (18 - 6 * index)) & 0x3f;
                text.push(char::from(BASE64_ALPHABET[sextet as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// The value of one base64 character, if it is one of the alphabet.
fn base64_value(character: u8) -> Option<u32> {
    let value = match character {
        b'A'..=b'Z' => character - b'A',
        b'a'..=b'z' => character - b'a' + 26,
        b'0'..=b'9' => character - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

/// The bytes `text` encodes in standard base64 with padding.
///
/// It refuses a length that is not a multiple of 4, a character outside the
/// alphabet, whitespace included, padding anywhere but at the end of the
/// last group, and bits set past the last byte, so each byte string has
/// exactly one text.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, InvalidBase64> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return Err(InvalidBase64);
    }
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let groups = text.len() / 4;
    for (number, group) in text.chunks(4).enumerate() {
        let padding = group.iter().rev().take_while(|c| **c == b'=').count();
        if padding > 2 || (padding > 0 && number + 1 != groups) {
            return Err(InvalidBase64);
        }
        let mut value = 0_u32;
        for (index, character) in group[..4 - padding].iter().enumerate() {
            value |= base64_value(*character).ok_or(InvalidBase64)? << (18 - 6 * index);
        }
        let len = 3 - padding;
        if value & ((1 << (8 * (3 - len))) - 1) != 0 {
            return Err(InvalidBase64);
        }
        bytes.extend_from_slice(&value.to_be_bytes()[1..=len]);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use super::*;
    use crate::error::ErrorCode;

    fn terminal(state: &str) -> Value {
        let running = state == "running";
        json!({
            "id": "blk_01jfz8m7r1n5c2h3k4p5q6r7sa",
            "workspace_id": "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
            "session_id": "ses_01jfz8m7r1n5c2h3k4p5q6r7s9",
            "command": "/bin/sh",
            "args": ["-c", "top"],
            "working_directory": "/home/ada",
            "env_names": ["PATH", "LANG"],
            "size": {"rows": 24, "cols": 80},
            "state": state,
            "exit_status": if running { Value::Null } else { json!({"kind": "signal", "signal": 9}) },
            "exit_reason": if running { Value::Null } else { json!("process_exited") },
            "scrollback_max_bytes": 1_048_576,
            "dropped": {"dropped_output_bytes": 0, "scrollback_rows": 12},
            "output_offset": 4096,
            "persisted_offset": 2048,
            "created_at": 1,
            "updated_at": 2,
            "ended_at": if running { Value::Null } else { json!(2) },
        })
    }

    fn screen() -> Value {
        json!({
            "rows": 2,
            "cols": 3,
            "alternate": true,
            "cursor": {"row": 1, "col": 2},
            "cells": [
                [
                    {"text": "o", "style": {"fg": {"kind": "palette", "index": 1}, "bold": true}},
                    {"text": "k", "style": {"bg": {"kind": "rgb", "r": 10, "g": 20, "b": 30}, "inverse": true}},
                    {},
                ],
                [
                    {"text": "é", "style": {"italic": true, "faint": true, "underline": true, "strikethrough": true}},
                    {"text": " "},
                    {},
                ],
            ],
        })
    }

    /// Adds unknown fields to `value` and every object nested in it.
    fn with_unknown_fields(value: Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut extended: serde_json::Map<String, Value> = object
                    .into_iter()
                    .map(|(key, value)| (key, with_unknown_fields(value)))
                    .collect();
                extended.insert("added_in_a_later_version".to_owned(), json!({"x": [1]}));
                Value::Object(extended)
            }
            Value::Array(items) => {
                Value::Array(items.into_iter().map(with_unknown_fields).collect())
            }
            other => other,
        }
    }

    fn parses_ignoring_unknown_fields<T>(value: Value)
    where
        T: DeserializeOwned + Serialize + PartialEq + fmt::Debug,
    {
        let plain: T = serde_json::from_value(value.clone()).unwrap();
        let extended: T = serde_json::from_value(with_unknown_fields(value.clone())).unwrap();
        assert_eq!(plain, extended);
        assert_eq!(serde_json::to_value(&plain).unwrap(), value);
    }

    #[test]
    fn every_terminal_record_and_body_round_trips_and_ignores_unknown_fields() {
        parses_ignoring_unknown_fields::<Terminal>(terminal("running"));
        parses_ignoring_unknown_fields::<Terminal>(terminal("exited"));
        parses_ignoring_unknown_fields::<CreateTerminalRequest>(json!({
            "command": "htop",
            "args": [],
            "working_directory": "/srv",
            "env": [{"name": "PATH"}, {"name": "LANG", "value": "C.UTF-8"}],
            "size": {"rows": 40, "cols": 120},
            "scrollback_max_bytes": 65536,
        }));
        parses_ignoring_unknown_fields::<CreateTerminalRequest>(json!({
            "command": "htop", "args": [], "env": [],
        }));
        parses_ignoring_unknown_fields::<CreateTerminalResponse>(
            json!({"terminal": terminal("running"), "seq": 7}),
        );
        parses_ignoring_unknown_fields::<ShowTerminalResponse>(
            json!({"terminal": terminal("exited")}),
        );
        parses_ignoring_unknown_fields::<TerminalInputRequest>(json!({"data": "bHMNCg=="}));
        parses_ignoring_unknown_fields::<TerminalInputResponse>(
            json!({"terminal_id": "blk_x", "written": 4}),
        );
        parses_ignoring_unknown_fields::<ResizeTerminalRequest>(
            json!({"size": {"rows": 50, "cols": 132}}),
        );
        parses_ignoring_unknown_fields::<ResizeTerminalResponse>(
            json!({"terminal": terminal("running"), "seq": 8}),
        );
        parses_ignoring_unknown_fields::<ResizeTerminalResponse>(
            json!({"terminal": terminal("running"), "seq": null}),
        );
        parses_ignoring_unknown_fields::<SignalTerminalRequest>(json!({"signal": "interrupt"}));
        parses_ignoring_unknown_fields::<SignalTerminalResponse>(
            json!({"terminal": terminal("running")}),
        );
        parses_ignoring_unknown_fields::<TerminalScreen>(screen());
        parses_ignoring_unknown_fields::<TerminalSnapshotResponse>(json!({
            "terminal_id": "blk_x",
            "state": "running",
            "output_offset": 4096,
            "screen": screen(),
        }));
        parses_ignoring_unknown_fields::<TerminalSnapshotResponse>(json!({
            "terminal_id": "blk_x",
            "state": "interrupted",
            "output_offset": 2048,
            "screen": screen(),
            "scrollback": ["$ make", "ok"],
        }));
        parses_ignoring_unknown_fields::<TerminalClientMessage>(
            json!({"type": "follow", "versions": [1], "from": 4096}),
        );
        for message in [
            json!({"type": "following", "version": 1, "from": 0, "output_offset": 12}),
            json!({"type": "resnapshot_required", "first_available_offset": 900, "output_offset": 1500}),
            json!({
                "type": "ended",
                "state": "exited",
                "exit_status": {"kind": "code", "code": 3},
                "exit_reason": "process_exited",
                "output_offset": 1500,
            }),
            json!({"type": "error", "code": "unknown_terminal", "message": "m"}),
        ] {
            parses_ignoring_unknown_fields::<TerminalServerMessage>(message);
        }
    }

    #[test]
    fn a_default_cell_is_an_empty_object_and_every_style_field_is_kept() {
        assert_eq!(
            serde_json::to_value(TerminalCell::default()).unwrap(),
            json!({})
        );
        let parsed: TerminalScreen = serde_json::from_value(screen()).unwrap();
        assert_eq!(parsed.cells.len(), usize::from(parsed.rows));
        assert!(
            parsed
                .cells
                .iter()
                .all(|row| row.len() == usize::from(parsed.cols))
        );
        let first = parsed.cells[0][0].style;
        assert_eq!(first.fg, TerminalColor::Palette { index: 1 });
        assert!(first.bold && !first.italic);
        assert_eq!(
            parsed.cells[0][1].style.bg,
            TerminalColor::Rgb {
                r: 10,
                g: 20,
                b: 30
            }
        );
        let last = parsed.cells[1][0].style;
        assert!(last.italic && last.faint && last.underline && last.strikethrough);
        assert!(parsed.cells[1][2].style.is_plain());
        let explicit: TerminalCell = serde_json::from_value(json!({
            "text": "",
            "style": {"fg": {"kind": "default"}, "bold": false},
        }))
        .unwrap();
        assert_eq!(explicit, TerminalCell::default());
        let unknown: TerminalColor =
            serde_json::from_value(json!({"kind": "hsl", "h": 1})).unwrap();
        assert_eq!(unknown, TerminalColor::Unknown);
    }

    #[test]
    fn states_reasons_and_signals_have_their_wire_names_and_keep_unknown_text() {
        for (state, name) in
            TerminalState::KNOWN
                .into_iter()
                .zip(["running", "exited", "interrupted"])
        {
            assert_eq!(state.as_str(), name);
            assert!(state.is_known());
            assert_eq!(serde_json::to_value(&state).unwrap(), json!(name));
            assert_eq!(
                serde_json::from_value::<TerminalState>(json!(name)).unwrap(),
                state
            );
        }
        assert!(!TerminalState::Running.is_ended());
        assert!(TerminalState::Exited.is_ended() && TerminalState::Interrupted.is_ended());
        let paused: TerminalState = serde_json::from_value(json!("paused")).unwrap();
        assert_eq!(paused, TerminalState::Unknown("paused".to_owned()));
        assert!(!paused.is_known() && !paused.is_ended());
        assert_eq!(serde_json::to_value(&paused).unwrap(), json!("paused"));

        for (reason, name) in TerminalExitReason::KNOWN.into_iter().zip([
            "process_exited",
            "daemon_shutdown",
            "daemon_restart",
        ]) {
            assert_eq!(reason.as_str(), name);
            assert_eq!(TerminalExitReason::parse(name), reason);
            assert_eq!(serde_json::to_value(&reason).unwrap(), json!(name));
        }
        assert_eq!(
            serde_json::to_value(TerminalExitReason::parse("oom")).unwrap(),
            json!("oom")
        );

        for (signal, name) in
            TerminalSignal::KNOWN
                .into_iter()
                .zip(["interrupt", "terminate", "hangup", "kill"])
        {
            assert_eq!(signal.as_str(), name);
            assert!(signal.is_known());
            assert_eq!(
                serde_json::from_value::<SignalTerminalRequest>(json!({"signal": name}))
                    .unwrap()
                    .signal,
                signal
            );
        }
        let stop: SignalTerminalRequest =
            serde_json::from_value(json!({"signal": "stop"})).unwrap();
        assert_eq!(stop.signal, TerminalSignal::Unknown("stop".to_owned()));
        assert!(!stop.signal.is_known());
    }

    #[test]
    fn exit_statuses_are_tagged_by_kind_and_keep_an_unknown_kind() {
        let code: TerminalExitStatus =
            serde_json::from_value(json!({"kind": "code", "code": 3})).unwrap();
        assert_eq!(code, TerminalExitStatus::Code { code: 3 });
        assert_eq!(
            serde_json::to_value(TerminalExitStatus::Signal { signal: 15 }).unwrap(),
            json!({"kind": "signal", "signal": 15})
        );
        let unknown: TerminalExitStatus =
            serde_json::from_value(json!({"kind": "core_dumped", "signal": 11})).unwrap();
        assert_eq!(unknown, TerminalExitStatus::Unknown);
    }

    #[test]
    fn the_output_stream_skips_unknown_messages_and_carries_type_tags() {
        let unknown: TerminalServerMessage =
            serde_json::from_value(json!({"type": "title", "title": "vim"})).unwrap();
        assert_eq!(unknown, TerminalServerMessage::Unknown);
        let unknown: TerminalClientMessage =
            serde_json::from_value(json!({"type": "pause"})).unwrap();
        assert_eq!(unknown, TerminalClientMessage::Unknown);
        let error: TerminalServerMessage = serde_json::from_value(json!({
            "type": "error", "code": "terminal_not_running", "message": "m",
        }))
        .unwrap();
        assert_eq!(
            error,
            TerminalServerMessage::Error(ErrorBody::new(ErrorCode::TerminalNotRunning, "m"))
        );
        assert_eq!(
            serde_json::to_value(TerminalClientMessage::Follow(Follow {
                versions: vec![1],
                from: 7
            }))
            .unwrap(),
            json!({"type": "follow", "versions": [1], "from": 7})
        );
    }

    #[test]
    fn output_frames_carry_their_offset_big_endian_before_the_bytes() {
        let frame = encode_output_frame(0x0102_0304_0506_0708, b"hi\x1b[0m");
        assert_eq!(&frame[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&frame[8..], b"hi\x1b[0m");
        let decoded = OutputFrame::decode(&frame).unwrap();
        assert_eq!(decoded.start, 0x0102_0304_0506_0708);
        assert_eq!(decoded.bytes, b"hi\x1b[0m");
        assert_eq!(decoded.end(), 0x0102_0304_0506_070e);
        let empty = encode_output_frame(5, b"");
        assert_eq!(OutputFrame::decode(&empty).unwrap().end(), 5);
        assert_eq!(
            OutputFrame::decode(&[0; 7]),
            Err(InvalidOutputFrame { len: 7 })
        );
    }

    #[test]
    fn base64_follows_the_rfc_4648_vectors_and_round_trips_every_byte() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
            (b"\xff\xfe\x00\x1b", "//4AGw=="),
        ] {
            assert_eq!(base64_encode(bytes), text);
            assert_eq!(base64_decode(text).unwrap(), bytes);
        }
        let every: Vec<u8> = (0..=255).collect();
        for len in 0..every.len() {
            let text = base64_encode(&every[..len]);
            assert_eq!(base64_decode(&text).unwrap(), &every[..len]);
        }
        let request = TerminalInputRequest::from_bytes(b"\x03q\r");
        assert_eq!(request.bytes().unwrap(), b"\x03q\r");
    }

    #[test]
    fn base64_refuses_every_text_that_is_not_canonical() {
        for text in [
            "Zg",
            "Zg=",
            "Zm9",
            "Z===",
            "Zg==Zg==",
            "Zm9v Yg==",
            "Zm9v\nYg==",
            "Zm-v",
            "Zm_v",
            "Zh==",
            "Zm9=",
            "=Zm9",
        ] {
            assert_eq!(base64_decode(text), Err(InvalidBase64), "{text:?}");
        }
        assert!(
            TerminalInputRequest {
                data: "not base64".to_owned()
            }
            .bytes()
            .is_err()
        );
    }

    #[test]
    fn sizes_are_bounded_and_default_to_24_by_80() {
        assert_eq!(TerminalSize::default(), TerminalSize { rows: 24, cols: 80 });
        assert!(TerminalSize::DEFAULT.is_valid());
        assert!(
            TerminalSize {
                rows: TerminalSize::MAX_ROWS,
                cols: TerminalSize::MAX_COLS
            }
            .is_valid()
        );
        for (rows, cols) in [
            (0, 80),
            (24, 0),
            (TerminalSize::MAX_ROWS + 1, 80),
            (24, TerminalSize::MAX_COLS + 1),
        ] {
            assert!(!TerminalSize { rows, cols }.is_valid());
        }
    }

    #[test]
    fn an_environment_value_never_shows_in_debug_and_names_are_checked() {
        let variable = TerminalEnvVar {
            name: "API_TOKEN".to_owned(),
            value: Some("marker-7f3a".to_owned()),
        };
        let shown = format!(
            "{:?}",
            CreateTerminalRequest {
                command: "sh".to_owned(),
                args: Vec::new(),
                working_directory: None,
                env: vec![variable],
                size: None,
                scrollback_max_bytes: None,
            }
        );
        assert!(shown.contains("API_TOKEN"));
        assert!(!shown.contains("marker-7f3a"));
        assert!(TerminalEnvVar::is_valid_name("PATH"));
        for name in ["", "A=B", "A\0"] {
            assert!(!TerminalEnvVar::is_valid_name(name));
        }
        assert_eq!(TERM_VALUE, "xterm-256color");
    }
}
