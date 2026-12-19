//! `noetaxis daemon terminal`: the client commands of terminal blocks, over
//! the terminal operations of session protocol version 1
//! (`docs/protocol/v1.md`, "Terminals").
//!
//! A terminal block is a process `noetaxisd` runs on a pseudo-terminal of its
//! own; its ID is the `blk_` ID of its block.
//! `create`, `show`, `input`, `resize` and `signal` are one request each on
//! the connection of [`crate::daemon_client`], `snapshot` prints the screen
//! the daemon answers, and `attach` prints the screen and then follows the
//! terminal's output stream, a WebSocket of its own.
//!
//! Lines on stdout:
//!
//! - a terminal is [`terminal_line`]: `terminal <ID> state=<STATE>
//!   exit=<code:N|signal:N|unknown|-> reason=<REASON|-> size=<ROWS>x<COLS>
//!   output_offset=<N> persisted_offset=<N|-> dropped_output_bytes=<N>
//!   scrollback_rows=<N> session=<SESSION_ID> command=<COMMAND>`, the command
//!   last as it may hold spaces;
//! - `create` prints `ok <ID> seq=<N>` and the terminal line, `resize` `ok
//!   <ID> seq=<N>` or `ok <ID> unchanged` and the terminal line, `signal`
//!   `ok <ID>` and the terminal line, `input` `ok <ID> written=<N>`, each
//!   mutating command but `resize` after the `idempotency-key <KEY>` line of
//!   a generated key;
//! - a snapshot is [`screen_header`], `screen <ID> state=<STATE>
//!   output_offset=<N> rows=<R> cols=<C> cursor=<ROW>,<COL>
//!   alternate=<true|false> history=<K>`, then the `K` rows of history asked
//!   for, oldest first, then the `R` rows of the screen from the top, each
//!   as its text ([`row_text`]) or, with `--styles`, with its styles as SGR
//!   escape sequences ([`styled_row`]);
//! - `attach` writes bytes, not lines: the escape sequences that repaint a
//!   terminal with the snapshot's screen ([`repaint`]), then the raw output
//!   from the snapshot's offset on, each byte once.
//!
//! The screen is drawn from the protocol's [`TerminalScreen`] alone; the
//! client has no terminal emulator of its own.
//!
//! When stdin and stdout are both a terminal, `attach` forwards keystrokes
//! as input: it puts the terminal in raw mode with the system's `stty`, run
//! as a child process on the same terminal, sends what is typed as input
//! requests with fresh idempotency keys, and restores the saved mode when it
//! ends; Ctrl-] ([`DETACH_BYTE`]) detaches.
//! A `kill -9` of the client leaves the terminal in raw mode, which `stty
//! sane` or `reset` restores.

use std::future::poll_fn;
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::process::{Command, Stdio};

use clap::{ArgGroup, Subcommand};
use futures_util::future::{self, Either};
use futures_util::{SinkExt, StreamExt};
use noetaxis_protocol::local;
use noetaxis_protocol::{
    CreateTerminalRequest, DisconnectReason, Event, EventType, Follow, MAX_TERMINAL_INPUT_BYTES,
    OutputFrame, SUPPORTED_VERSIONS, Terminal, TerminalCell, TerminalCellStyle,
    TerminalClientMessage, TerminalColor, TerminalEnded, TerminalEnvVar, TerminalExitReason,
    TerminalExitStatus, TerminalScreen, TerminalServerMessage, TerminalSignal, TerminalSize,
    TerminalSnapshotResponse,
};
use serde_json::Value;
use tokio::io::{AsyncRead, ReadBuf};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use crate::Failure;
use crate::daemon_client::{
    Client, ClientError, Endpoint, KeyArg, absolute, escape, generate_key, ok_line,
};
use crate::daemon_remote::DaemonStream;

/// The byte that detaches an interactive `attach`: Ctrl-], as telnet uses.
const DETACH_BYTE: u8 = 0x1d;

/// The most bytes of one read of the keyboard, sent as one input request.
const KEYBOARD_CHUNK: usize = 4096;

/// The signals of protocol version 1, by their wire names.
const SIGNALS: [&str; 4] = ["interrupt", "terminate", "hangup", "kill"];

/// The escape sequence that switches a terminal to its alternate screen,
/// saving the cursor; `l` instead of `h` switches back.
const ALTERNATE_ON: &[u8] = b"\x1b[?1049h";

/// The escape sequence that switches a terminal back from its alternate
/// screen.
const ALTERNATE_OFF: &[u8] = b"\x1b[?1049l";

#[derive(Debug, Subcommand)]
pub(crate) enum TerminalCommand {
    /// Creates a terminal block in an open session, starting COMMAND with
    /// ARGS on a new pseudo-terminal, and prints `ok <ID> seq=<N>` and its
    /// terminal line.
    ///
    /// The process gets no variable of the daemon's environment but those
    /// named with --env, and TERM=xterm-256color. A name a registered
    /// source reads its password from is refused with invalid_request. A
    /// program the daemon cannot start is refused with
    /// terminal_spawn_failed, and nothing is recorded.
    Create {
        /// The session ID.
        session_id: String,
        /// The directory to start in, on the daemon's machine; a relative
        /// one is made absolute against the current directory when the
        /// daemon is local. Without it, the home directory of the user the
        /// daemon runs as.
        #[arg(long, value_name = "DIR")]
        cwd: Option<PathBuf>,
        /// A variable of the process's environment, with its value, or, as
        /// NAME alone, with the value the daemon's own environment holds;
        /// repeat the flag for several. The daemon records the names, never
        /// the values.
        #[arg(long = "env", value_name = "NAME[=VALUE]", value_parser = parse_env)]
        env: Vec<TerminalEnvVar>,
        /// Its rows; without it, 24.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..))]
        rows: Option<u16>,
        /// Its columns; without it, 80.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..))]
        cols: Option<u16>,
        /// The most bytes of history it keeps, at most the daemon's cap,
        /// `noetaxisd run --terminal-scrollback-bytes`; without it, the cap.
        #[arg(long, value_name = "BYTES", value_parser = clap::value_parser!(u64).range(1..))]
        scrollback_bytes: Option<u64>,
        #[command(flatten)]
        key: KeyArg,
        /// The program and its arguments, after `--`: an absolute path, or
        /// a name the daemon looks up on the PATH given with --env.
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Prints the terminal line of a terminal: its state, its exit status
    /// and reason once it ended, its size, its output and persisted offsets
    /// and its drop record.
    Show {
        /// The terminal ID.
        terminal_id: String,
    },
    /// Prints the screen of a terminal as the daemon holds it now, in any
    /// state, without the process redrawing.
    ///
    /// The first line is `screen <ID> state=<STATE> output_offset=<N>
    /// rows=<R> cols=<C> cursor=<ROW>,<COL> alternate=<true|false>
    /// history=<K>`: the offset is that of the next output byte the screen
    /// does not reflect, the cursor counts from 0 at the top left, and
    /// alternate is whether a full-screen program's alternate screen is
    /// active. Then come K rows of history, oldest first, then the R rows of
    /// the screen from the top, each as its text: a cell with no text, such
    /// as the right half of a wide character, is a space, and the spaces at
    /// the end of a row are left out. An interrupted terminal's screen is
    /// the one the daemon last saved.
    Snapshot {
        /// The terminal ID.
        terminal_id: String,
        /// Prints each row with the colors and attributes of its cells as
        /// SGR escape sequences, each row ending with its attributes reset,
        /// so a terminal shows the rows as the program drew them.
        #[arg(long)]
        styles: bool,
        /// Also prints at most N rows of history above the screen.
        #[arg(long, value_name = "N")]
        scrollback: Option<u64>,
    },
    /// Shows a terminal and follows its output until it ends.
    ///
    /// It takes a snapshot, writes escape sequences that repaint a terminal
    /// with its screen (the alternate screen, every cell with its style, the
    /// cursor), then writes the raw output bytes from the snapshot's offset
    /// on, each exactly once, until the terminal ends or the output reaches
    /// --until-offset. When the daemon answers that it cannot continue,
    /// resnapshot_required, it repaints from a new snapshot and follows from
    /// there. Ending attach never stops the process.
    ///
    /// When stdin and stdout are both a terminal, and without --read-only,
    /// it puts this terminal in raw mode with stty and sends every keystroke
    /// as input, Ctrl-C included; Ctrl-] detaches. A device without the
    /// terminal input grant has its first keystroke refused with
    /// policy_denied, which ends attach; --read-only only watches.
    Attach {
        /// The terminal ID.
        terminal_id: String,
        /// Stops once the output up to this offset is written, exiting 0;
        /// a terminal that ends before it ends attach as well.
        #[arg(long, value_name = "OFFSET")]
        until_offset: Option<u64>,
        /// Sends no keystroke, even on a terminal.
        #[arg(long)]
        read_only: bool,
        /// Resizes the terminal block to the size of this terminal before
        /// attaching, as a resize does; stdin must be a terminal.
        #[arg(long)]
        fit: bool,
    },
    /// Writes bytes to a terminal as its keyboard would and prints `ok <ID>
    /// written=<N>`.
    ///
    /// The bytes are TEXT as given, TEXT with its backslash escapes
    /// replaced (--escapes), or all of stdin (--stdin), at most 65536 of
    /// them. Each request is written whole, never mixed with another's. A
    /// terminal that ended is refused with terminal_not_running.
    #[command(group(ArgGroup::new("data").required(true).args(["text", "stdin"])))]
    Input {
        /// The terminal ID.
        terminal_id: String,
        /// The text to type; a carriage return, which the Enter key sends,
        /// needs --escapes and `\r`.
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
        /// Replaces the escapes of TEXT: `\r`, `\n`, `\t`, `\e` (escape),
        /// `\a`, `\b`, `\0`, `\\` and `\xHH`, any byte in two hexadecimal
        /// digits.
        #[arg(long, short = 'e', requires = "text")]
        escapes: bool,
        /// Sends all of stdin, byte for byte.
        #[arg(long)]
        stdin: bool,
        #[command(flatten)]
        key: KeyArg,
    },
    /// Resizes a terminal, which sends its process SIGWINCH, and prints `ok
    /// <ID> seq=<N>` and its terminal line.
    ///
    /// A terminal has one size for every client, the last one set. A resize
    /// to the size it already has changes nothing and prints `ok <ID>
    /// unchanged`, so a resize is safe to send again and takes no
    /// idempotency key.
    Resize {
        /// The terminal ID.
        terminal_id: String,
        /// Its new rows.
        #[arg(value_parser = clap::value_parser!(u16).range(1..))]
        rows: u16,
        /// Its new columns.
        #[arg(value_parser = clap::value_parser!(u16).range(1..))]
        cols: u16,
    },
    /// Sends a signal to a terminal's process and prints `ok <ID>` and its
    /// terminal line.
    ///
    /// interrupt is SIGINT, terminate SIGTERM, hangup SIGHUP and kill
    /// SIGKILL. When the signal ends the process, `show` and the
    /// terminal.exited event name it as exit=signal:N.
    Signal {
        /// The terminal ID.
        terminal_id: String,
        /// The signal.
        #[arg(value_parser = SIGNALS)]
        signal: String,
        #[command(flatten)]
        key: KeyArg,
    },
}

/// The variable `NAME` or `NAME=VALUE` of `--env`.
fn parse_env(text: &str) -> Result<TerminalEnvVar, String> {
    let (name, value) = match text.split_once('=') {
        Some((name, value)) => (name, Some(value.to_owned())),
        None => (text, None),
    };
    if !TerminalEnvVar::is_valid_name(name) {
        return Err("a variable needs a name, before any `=`".to_owned());
    }
    Ok(TerminalEnvVar {
        name: name.to_owned(),
        value,
    })
}

/// Runs the `terminal` command `command` on `client`, or, for `attach`, on
/// `client` and the output stream of the daemon of `endpoint`.
pub(crate) async fn run(
    endpoint: &Endpoint,
    client: &mut Client,
    command: TerminalCommand,
    out: &mut impl Write,
) -> Result<(), Failure> {
    match command {
        TerminalCommand::Create {
            session_id,
            cwd,
            env,
            rows,
            cols,
            scrollback_bytes,
            key,
            command,
        } => {
            let Some((program, args)) = command.split_first() else {
                return Err(ClientError::Local("a terminal needs a command".to_owned()).into());
            };
            let working_directory = match cwd {
                None => None,
                Some(dir) if endpoint.is_remote() => Some(
                    dir.into_os_string()
                        .into_string()
                        .map_err(|_| ClientError::Local("the --cwd is not UTF-8".to_owned()))?,
                ),
                Some(dir) => Some(absolute(&dir)?),
            };
            let size = (rows.is_some() || cols.is_some()).then(|| TerminalSize {
                rows: rows.unwrap_or(TerminalSize::DEFAULT.rows),
                cols: cols.unwrap_or(TerminalSize::DEFAULT.cols),
            });
            let request = CreateTerminalRequest {
                command: program.clone(),
                args: args.to_vec(),
                working_directory,
                env,
                size,
                scrollback_max_bytes: scrollback_bytes,
            };
            let key = key.resolve(out)?;
            let created = client.create_terminal(&session_id, &key, &request).await?;
            writeln!(out, "{}", ok_line(&created.terminal.id, Some(created.seq)))?;
            writeln!(out, "{}", terminal_line(&created.terminal))?;
        }
        TerminalCommand::Show { terminal_id } => {
            let shown = client.show_terminal(&terminal_id).await?;
            writeln!(out, "{}", terminal_line(&shown.terminal))?;
        }
        TerminalCommand::Snapshot {
            terminal_id,
            styles,
            scrollback,
        } => {
            let snapshot = client.terminal_snapshot(&terminal_id, scrollback).await?;
            write_snapshot(out, &snapshot, styles)?;
        }
        TerminalCommand::Attach {
            terminal_id,
            until_offset,
            read_only,
            fit,
        } => {
            if fit {
                let size = this_terminal_size()?;
                client.resize_terminal(&terminal_id, size).await?;
            }
            let interactive = !read_only && io::stdin().is_terminal() && io::stdout().is_terminal();
            let keyboard = if interactive {
                Some(Keyboard::open()?)
            } else {
                None
            };
            attach(endpoint, client, &terminal_id, until_offset, keyboard, out).await?;
        }
        TerminalCommand::Input {
            terminal_id,
            text,
            escapes,
            stdin,
            key,
        } => {
            let bytes = input_bytes(text, escapes, stdin)?;
            if bytes.len() > MAX_TERMINAL_INPUT_BYTES {
                return Err(ClientError::Local(format!(
                    "the input holds {} bytes, more than the {MAX_TERMINAL_INPUT_BYTES} one \
                     request takes",
                    bytes.len()
                ))
                .into());
            }
            let key = key.resolve(out)?;
            let written = client.terminal_input(&terminal_id, &key, &bytes).await?;
            writeln!(
                out,
                "ok {} written={}",
                written.terminal_id, written.written
            )?;
        }
        TerminalCommand::Resize {
            terminal_id,
            rows,
            cols,
        } => {
            let resized = client
                .resize_terminal(&terminal_id, TerminalSize { rows, cols })
                .await?;
            writeln!(out, "{}", ok_line(&resized.terminal.id, resized.seq))?;
            writeln!(out, "{}", terminal_line(&resized.terminal))?;
        }
        TerminalCommand::Signal {
            terminal_id,
            signal,
            key,
        } => {
            let key = key.resolve(out)?;
            let signalled = client
                .signal_terminal(&terminal_id, &key, TerminalSignal::parse(&signal))
                .await?;
            writeln!(out, "ok {}", signalled.terminal.id)?;
            writeln!(out, "{}", terminal_line(&signalled.terminal))?;
        }
    }
    Ok(())
}

/// The bytes of `input`: `text` as given or with its escapes replaced, or
/// all of stdin.
fn input_bytes(text: Option<String>, escapes: bool, stdin: bool) -> Result<Vec<u8>, ClientError> {
    match text {
        Some(text) if escapes => unescape(&text).map_err(ClientError::Local),
        Some(text) => Ok(text.into_bytes()),
        None if stdin => {
            let mut bytes = Vec::new();
            io::stdin()
                .lock()
                .read_to_end(&mut bytes)
                .map_err(|error| ClientError::Local(format!("cannot read stdin: {error}")))?;
            Ok(bytes)
        }
        None => Err(ClientError::Local(
            "give the input as TEXT or with --stdin".to_owned(),
        )),
    }
}

/// The bytes of `text` with its backslash escapes replaced: `\r`, `\n`,
/// `\t`, `\e`, `\a`, `\b`, `\0`, `\\` and `\xHH`.
fn unescape(text: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            let mut buffer = [0_u8; 4];
            bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
            continue;
        }
        let byte = match characters.next() {
            Some('r') => b'\r',
            Some('n') => b'\n',
            Some('t') => b'\t',
            Some('e') => 0x1b,
            Some('a') => 0x07,
            Some('b') => 0x08,
            Some('0') => 0,
            Some('\\') => b'\\',
            Some('x') => {
                let digits: String = characters.by_ref().take(2).collect();
                if digits.len() != 2 {
                    return Err(format!(
                        "the escape \\x{digits} needs two hexadecimal digits"
                    ));
                }
                u8::from_str_radix(&digits, 16)
                    .map_err(|_| format!("the escape \\x{digits} needs two hexadecimal digits"))?
            }
            Some(other) => return Err(format!("the escape \\{other} is not one --escapes knows")),
            None => return Err("the text ends with a lone backslash".to_owned()),
        };
        bytes.push(byte);
    }
    Ok(bytes)
}

/// `terminal <ID> state=<STATE> exit=<EXIT> reason=<REASON|->
/// size=<ROWS>x<COLS> output_offset=<N> persisted_offset=<N|->
/// dropped_output_bytes=<N> scrollback_rows=<N> session=<SESSION_ID>
/// command=<COMMAND>`, the command last as it may hold spaces.
pub(crate) fn terminal_line(terminal: &Terminal) -> String {
    format!(
        "terminal {} state={} exit={} reason={} size={}x{} output_offset={} \
         persisted_offset={} dropped_output_bytes={} scrollback_rows={} session={} command={}",
        terminal.id,
        escape(terminal.state.as_str()),
        exit_text(terminal.exit_status.as_ref()),
        reason_text(terminal.exit_reason.as_ref()),
        terminal.size.rows,
        terminal.size.cols,
        terminal.output_offset,
        terminal
            .persisted_offset
            .map_or_else(|| "-".to_owned(), |offset| offset.to_string()),
        terminal.dropped.dropped_output_bytes,
        terminal.dropped.scrollback_rows,
        escape(&terminal.session_id),
        escape(&terminal.command)
    )
}

/// `code:<N>`, `signal:<N>`, `unknown` for a kind this client does not know,
/// or `-` for none.
fn exit_text(status: Option<&TerminalExitStatus>) -> String {
    match status {
        None => "-".to_owned(),
        Some(TerminalExitStatus::Code { code }) => format!("code:{code}"),
        Some(TerminalExitStatus::Signal { signal }) => format!("signal:{signal}"),
        Some(TerminalExitStatus::Unknown) => "unknown".to_owned(),
    }
}

/// The exit reason as it is written on the wire, or `-` for none.
fn reason_text(reason: Option<&TerminalExitReason>) -> String {
    reason.map_or_else(|| "-".to_owned(), |reason| escape(reason.as_str()))
}

/// The fields a terminal event adds to its event line: `state=<STATE>
/// exit=<EXIT> reason=<REASON|-> output_offset=<N>` for the end of a
/// terminal, `size=<ROWS>x<COLS>` for a resize, and nothing for any other
/// event. A field the payload does not hold readably is `unknown`.
pub(crate) fn event_fields(event: &Event) -> Option<String> {
    let payload = &event.payload;
    let number = |name: &str| {
        payload
            .get(name)
            .and_then(Value::as_u64)
            .map_or_else(|| "unknown".to_owned(), |value| value.to_string())
    };
    match event.event_type {
        EventType::TerminalExited | EventType::TerminalInterrupted => {
            let state = payload
                .get("state")
                .and_then(Value::as_str)
                .map_or_else(|| "unknown".to_owned(), escape);
            let exit = match payload.get("exit_status") {
                None | Some(Value::Null) => "-".to_owned(),
                Some(status) => serde_json::from_value::<TerminalExitStatus>(status.clone())
                    .map_or_else(|_| "unknown".to_owned(), |status| exit_text(Some(&status))),
            };
            let reason = match payload.get("exit_reason") {
                None | Some(Value::Null) => "-".to_owned(),
                Some(reason) => reason.as_str().map_or_else(|| "unknown".to_owned(), escape),
            };
            Some(format!(
                "state={state} exit={exit} reason={reason} output_offset={}",
                number("output_offset")
            ))
        }
        EventType::TerminalResized => Some(format!("size={}x{}", number("rows"), number("cols"))),
        _ => None,
    }
}

/// The header of a snapshot, `screen <ID> state=<STATE> output_offset=<N>
/// rows=<R> cols=<C> cursor=<ROW>,<COL> alternate=<true|false>
/// history=<K>`, `K` being the rows of history it holds.
pub(crate) fn screen_header(snapshot: &TerminalSnapshotResponse) -> String {
    let screen = &snapshot.screen;
    format!(
        "screen {} state={} output_offset={} rows={} cols={} cursor={},{} alternate={} \
         history={}",
        snapshot.terminal_id,
        escape(snapshot.state.as_str()),
        snapshot.output_offset,
        screen.rows,
        screen.cols,
        screen.cursor.row,
        screen.cursor.col,
        screen.alternate,
        snapshot.scrollback.as_ref().map_or(0, Vec::len)
    )
}

/// The header, the rows of history and the rows of the screen of
/// `snapshot`, with their styles when `styles` is set.
fn write_snapshot(
    out: &mut impl Write,
    snapshot: &TerminalSnapshotResponse,
    styles: bool,
) -> io::Result<()> {
    writeln!(out, "{}", screen_header(snapshot))?;
    for row in snapshot.scrollback.iter().flatten() {
        writeln!(out, "{}", printable(row).trim_end_matches(' '))?;
    }
    for row in &snapshot.screen.cells {
        let line = if styles {
            styled_row(row)
        } else {
            row_text(row)
        };
        writeln!(out, "{line}")?;
    }
    Ok(())
}

/// `text` with every control character, which no cell of a screen holds,
/// shown as U+FFFD, so a row stays one line that sends a terminal no
/// command.
fn printable(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                char::REPLACEMENT_CHARACTER
            } else {
                character
            }
        })
        .collect()
}

/// What a cell shows: its text, or a space for a cell with no text.
fn cell_text(cell: &TerminalCell) -> String {
    if cell.text.is_empty() {
        " ".to_owned()
    } else {
        printable(&cell.text)
    }
}

/// The text of a row of cells, a cell with no text read as a space and the
/// spaces at the end left out.
pub(crate) fn row_text(row: &[TerminalCell]) -> String {
    let text: String = row.iter().map(cell_text).collect();
    text.trim_end_matches(' ').to_owned()
}

/// A row of cells with the style of each run of cells as an SGR escape
/// sequence before it, and the attributes reset at the end when any was
/// set; the cells at the end that show nothing are left out.
pub(crate) fn styled_row(row: &[TerminalCell]) -> String {
    let shown = row
        .iter()
        .rposition(|cell| !cell.text.trim().is_empty() || !cell.style.is_plain())
        .map_or(0, |last| last + 1);
    let mut line = String::new();
    let mut current = TerminalCellStyle::default();
    for cell in &row[..shown] {
        if cell.style != current {
            line.push_str(&sgr(&cell.style));
            current = cell.style;
        }
        line.push_str(&cell_text(cell));
    }
    if !current.is_plain() {
        line.push_str(&sgr(&TerminalCellStyle::default()));
    }
    line
}

/// The SGR escape sequence that sets exactly `style`: a reset, then each
/// attribute and color it has; the default style is `ESC [ 0 m`.
pub(crate) fn sgr(style: &TerminalCellStyle) -> String {
    let mut parameters = vec!["0".to_owned()];
    for (set, parameter) in [
        (style.bold, "1"),
        (style.faint, "2"),
        (style.italic, "3"),
        (style.underline, "4"),
        (style.inverse, "7"),
        (style.strikethrough, "9"),
    ] {
        if set {
            parameters.push(parameter.to_owned());
        }
    }
    parameters.extend(color_parameters(style.fg, 38));
    parameters.extend(color_parameters(style.bg, 48));
    format!("\x1b[{}m", parameters.join(";"))
}

/// The SGR parameters of `color` as a foreground (`base` 38) or background
/// (`base` 48) color; none for the default color or one this client does
/// not know.
fn color_parameters(color: TerminalColor, base: u8) -> Option<String> {
    match color {
        TerminalColor::Palette { index } => Some(format!("{base};5;{index}")),
        TerminalColor::Rgb { r, g, b } => Some(format!("{base};2;{r};{g};{b}")),
        TerminalColor::Default | TerminalColor::Unknown => None,
    }
}

/// The escape sequences that repaint a terminal with `screen`: the alternate
/// screen switched on or off as the screen has it, the screen cleared, every
/// cell with text or a style written at its place in its style, and the
/// cursor moved to the screen's.
///
/// Each run of cells is placed with an absolute cursor move, so a wide
/// character, which covers the next cell too, never shifts what follows; the
/// blank cells with a style are written before the text, so the text of a
/// wide character covers its own second cell.
pub(crate) fn repaint(screen: &TerminalScreen) -> Vec<u8> {
    let mut paint = Vec::new();
    paint.extend_from_slice(if screen.alternate {
        ALTERNATE_ON
    } else {
        ALTERNATE_OFF
    });
    paint.extend_from_slice(b"\x1b[0m\x1b[H\x1b[2J");
    let mut current = TerminalCellStyle::default();
    for (row, cells) in screen.cells.iter().enumerate() {
        let blanks = cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.text.is_empty() && !cell.style.is_plain());
        let texts = cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| !cell.text.is_empty());
        let mut at = None;
        for (col, cell) in blanks.chain(texts) {
            if at != Some(col) {
                paint.extend_from_slice(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
            }
            if cell.style != current {
                paint.extend_from_slice(sgr(&cell.style).as_bytes());
                current = cell.style;
            }
            paint.extend_from_slice(cell_text(cell).as_bytes());
            at = Some(col + 1);
        }
    }
    paint.extend_from_slice(
        format!(
            "\x1b[0m\x1b[{};{}H",
            u32::from(screen.cursor.row) + 1,
            u32::from(screen.cursor.col) + 1
        )
        .as_bytes(),
    );
    paint
}

/// Whether a terminal shows its alternate screen after `bytes`, when it did
/// as `alternate` says before them; only the switches of mode 1049 count.
fn alternate_after(bytes: &[u8], alternate: bool) -> bool {
    let last = |sequence: &[u8]| {
        bytes
            .windows(sequence.len())
            .rposition(|window| window == sequence)
    };
    match (last(ALTERNATE_ON), last(ALTERNATE_OFF)) {
        (Some(on), Some(off)) => on > off,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => alternate,
    }
}

/// How one follow of the output stream ended.
enum Followed {
    /// The terminal ended after its last byte.
    Ended(TerminalEnded),
    /// The output reached `--until-offset`.
    Reached,
    /// The daemon cannot continue: a new snapshot is needed.
    Resnapshot,
    /// The person typed the detach key.
    Detached,
}

/// Repaints the screen of the terminal `terminal_id` and follows its output
/// on `out` until it ends, `until` is reached or the person detaches,
/// forwarding what `keyboard` reads as input when there is one.
async fn attach(
    endpoint: &Endpoint,
    client: &mut Client,
    terminal_id: &str,
    until: Option<u64>,
    mut keyboard: Option<Keyboard>,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let followed = loop {
        let snapshot = client.terminal_snapshot(terminal_id, None).await?;
        out.write_all(&repaint(&snapshot.screen))?;
        out.flush()?;
        let mut alternate = snapshot.screen.alternate;
        if until.is_some_and(|until| snapshot.output_offset >= until) {
            break (Followed::Reached, alternate);
        }
        let mut socket = endpoint
            .open_socket(&local::terminal_output_path(terminal_id), "output stream")
            .await?;
        let follow = TerminalClientMessage::Follow(Follow {
            versions: SUPPORTED_VERSIONS.to_vec(),
            from: snapshot.output_offset,
        });
        let follow = serde_json::to_string(&follow)
            .map_err(|error| ClientError::Local(format!("cannot write the follow: {error}")))?;
        socket
            .send(Message::text(follow))
            .await
            .map_err(|error| ClientError::Local(format!("cannot follow the output: {error}")))?;
        let mut stream = OutputStream {
            socket,
            next: snapshot.output_offset,
            until,
        };
        let followed = stream
            .follow(client, terminal_id, keyboard.as_mut(), &mut alternate, out)
            .await?;
        if !matches!(followed, Followed::Resnapshot) {
            break (followed, alternate);
        }
    };
    if let Some(keyboard) = keyboard {
        let (followed, alternate) = &followed;
        keyboard.close(*alternate, out)?;
        let note = match followed {
            Followed::Ended(ended) => format!(
                "note: terminal {terminal_id} ended state={} exit={} reason={}",
                escape(ended.state.as_str()),
                exit_text(ended.exit_status.as_ref()),
                reason_text(ended.exit_reason.as_ref())
            ),
            _ => format!("note: detached from terminal {terminal_id}, which keeps running"),
        };
        // A note that cannot be written loses nothing attach did.
        let _ = writeln!(io::stderr(), "{note}");
    }
    Ok(())
}

/// One follow of a terminal's output stream.
struct OutputStream {
    socket: WebSocketStream<DaemonStream>,
    /// The output offset of the next byte to write.
    next: u64,
    /// The offset to stop at, if any.
    until: Option<u64>,
}

/// What [`OutputStream::follow`] waits for next.
enum Step {
    /// A message of the output stream, or its end.
    Message(Option<Result<Message, tokio_tungstenite::tungstenite::Error>>),
    /// A read of the keyboard.
    Keys(io::Result<Vec<u8>>),
}

impl OutputStream {
    /// Writes the output bytes it receives on `out`, each offset once, until
    /// the terminal ends, the output reaches `until`, the daemon asks for a
    /// new snapshot or the person detaches; sends what `keyboard` reads to
    /// the terminal `terminal_id` with `client`. `alternate` follows the
    /// alternate screen switches of the output.
    async fn follow(
        &mut self,
        client: &mut Client,
        terminal_id: &str,
        mut keyboard: Option<&mut Keyboard>,
        alternate: &mut bool,
        out: &mut impl Write,
    ) -> Result<Followed, Failure> {
        loop {
            let step = match keyboard.as_deref_mut() {
                Some(keys) => {
                    match future::select(pin!(self.socket.next()), pin!(keys.read())).await {
                        Either::Left((message, _)) => Step::Message(message),
                        Either::Right((keys, _)) => Step::Keys(keys),
                    }
                }
                None => Step::Message(self.socket.next().await),
            };
            let message = match step {
                Step::Keys(Ok(keys)) if keys.is_empty() => {
                    // The keyboard ended; the output is still followed.
                    keyboard = None;
                    continue;
                }
                Step::Keys(Ok(keys)) => {
                    let (typed, detached) = match keys.iter().position(|key| *key == DETACH_BYTE) {
                        Some(at) => (&keys[..at], true),
                        None => (&keys[..], false),
                    };
                    if !typed.is_empty() {
                        client
                            .terminal_input(terminal_id, &generate_key()?, typed)
                            .await?;
                    }
                    if detached {
                        return Ok(Followed::Detached);
                    }
                    continue;
                }
                Step::Keys(Err(error)) => {
                    return Err(
                        ClientError::Local(format!("cannot read the keyboard: {error}")).into(),
                    );
                }
                Step::Message(None) => {
                    return Err(output_closed(None, self.next).into());
                }
                Step::Message(Some(Err(error))) => {
                    return Err(ClientError::Local(format!(
                        "the output stream failed at offset {}: {error}",
                        self.next
                    ))
                    .into());
                }
                Step::Message(Some(Ok(message))) => message,
            };
            match message {
                Message::Binary(frame) => {
                    let frame = OutputFrame::decode(&frame)
                        .map_err(|error| ClientError::Local(error.to_string()))?;
                    if frame.start > self.next {
                        // A gap is never filled silently: start again from a
                        // snapshot.
                        return Ok(Followed::Resnapshot);
                    }
                    // A byte already written is not written again.
                    let skip = usize::try_from(self.next - frame.start).unwrap_or(usize::MAX);
                    let fresh = frame.bytes.get(skip..).unwrap_or_default();
                    let room = self
                        .until
                        .map_or(u64::MAX, |until| until.saturating_sub(self.next));
                    let take =
                        usize::try_from(room).map_or(fresh.len(), |room| room.min(fresh.len()));
                    let written = &fresh[..take];
                    out.write_all(written)?;
                    out.flush()?;
                    *alternate = alternate_after(written, *alternate);
                    self.next += written.len() as u64;
                    if self.until.is_some_and(|until| self.next >= until) {
                        return Ok(Followed::Reached);
                    }
                }
                Message::Text(text) => {
                    let message: TerminalServerMessage = serde_json::from_str(text.as_str())
                        .map_err(|error| {
                            ClientError::Local(format!(
                                "the daemon sent an output stream message that is not protocol \
                                 JSON: {error}"
                            ))
                        })?;
                    match message {
                        TerminalServerMessage::Following(_) => {}
                        TerminalServerMessage::ResnapshotRequired(_) => {
                            return Ok(Followed::Resnapshot);
                        }
                        TerminalServerMessage::Ended(ended) => return Ok(Followed::Ended(ended)),
                        TerminalServerMessage::Error(body) => {
                            return Err(ClientError::Refused(body).into());
                        }
                        TerminalServerMessage::Unknown => {}
                    }
                }
                Message::Close(frame) => {
                    let reason = frame
                        .as_ref()
                        .and_then(|frame| DisconnectReason::from_close_code(frame.code.into()));
                    if reason == Some(DisconnectReason::ResnapshotRequired) {
                        return Ok(Followed::Resnapshot);
                    }
                    return Err(output_closed(reason, self.next).into());
                }
                // tungstenite answers pings itself.
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }
}

/// The error of a close of the output stream by the daemon, with `reason`,
/// before the terminal ended, at the output offset `offset`.
fn output_closed(reason: Option<DisconnectReason>, offset: u64) -> ClientError {
    match reason {
        Some(DisconnectReason::DeviceRevoked) => ClientError::Local(format!(
            "{}: the daemon revoked this device and closed the output stream at offset {offset}",
            DisconnectReason::DeviceRevoked
        )),
        Some(reason) => ClientError::Local(format!(
            "{reason}: the daemon closed the output stream at offset {offset}; attach again"
        )),
        None => ClientError::Local(format!(
            "the daemon closed the output stream at offset {offset}; attach again"
        )),
    }
}

/// The keyboard of an interactive `attach`: stdin, a terminal put in raw
/// mode, which [`Keyboard::close`] restores.
struct Keyboard {
    stdin: tokio::io::Stdin,
    /// The terminal's mode before, as `stty -g` printed it.
    saved: String,
}

impl Keyboard {
    /// Saves the mode of the terminal on stdin and puts it in raw mode
    /// without echo, so every keystroke reaches the terminal block.
    fn open() -> Result<Self, ClientError> {
        let saved = stty(&["-g"])?;
        stty(&["raw", "-echo"])?;
        Ok(Self {
            stdin: tokio::io::stdin(),
            saved: saved.trim().to_owned(),
        })
    }

    /// The next keystrokes, empty once stdin ended.
    async fn read(&mut self) -> io::Result<Vec<u8>> {
        let mut buffer = [0_u8; KEYBOARD_CHUNK];
        let mut read = ReadBuf::new(&mut buffer);
        poll_fn(|context| Pin::new(&mut self.stdin).poll_read(context, &mut read)).await?;
        Ok(read.filled().to_vec())
    }

    /// Resets the attributes, leaves the alternate screen when the terminal
    /// block's screen was on it, and restores the terminal's saved mode.
    fn close(self, alternate: bool, out: &mut impl Write) -> io::Result<()> {
        out.write_all(b"\x1b[0m")?;
        if alternate {
            out.write_all(ALTERNATE_OFF)?;
        }
        out.write_all(b"\r\n")?;
        out.flush()?;
        drop(self);
        Ok(())
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        // Nothing more can be done when the saved mode cannot be restored;
        // `stty sane` restores a usable one.
        let _ = stty(&[self.saved.as_str()]);
    }
}

/// Runs `stty args` on the terminal on stdin and answers what it printed.
fn stty(args: &[&str]) -> Result<String, ClientError> {
    let output = Command::new("stty")
        .args(args)
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| ClientError::Local(format!("cannot run stty: {error}")))?;
    if !output.status.success() {
        return Err(ClientError::Local(format!(
            "stty {} failed with {}",
            args.join(" "),
            output.status
        )));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| ClientError::Local("stty printed text that is not UTF-8".to_owned()))
}

/// The size of the terminal on stdin, from `stty size`.
fn this_terminal_size() -> Result<TerminalSize, ClientError> {
    if !io::stdin().is_terminal() {
        return Err(ClientError::Local(
            "--fit needs a terminal on stdin to read its size".to_owned(),
        ));
    }
    let printed = stty(&["size"])?;
    let mut numbers = printed.split_whitespace().map(str::parse::<u16>);
    match (numbers.next(), numbers.next()) {
        (Some(Ok(rows)), Some(Ok(cols))) if rows > 0 && cols > 0 => Ok(TerminalSize { rows, cols }),
        _ => Err(ClientError::Local(format!(
            "stty size printed {:?}, not the rows and columns of a terminal",
            printed.trim()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use noetaxis_protocol::{TerminalCursor, TerminalState};
    use serde_json::json;

    use super::*;

    fn terminal() -> Terminal {
        serde_json::from_value(json!({
            "id": "blk_t",
            "workspace_id": "ws_a",
            "session_id": "ses_a",
            "command": "/bin/sh\nx",
            "args": ["-c", "top"],
            "working_directory": "/home/ada",
            "env_names": ["PATH"],
            "size": {"rows": 24, "cols": 80},
            "state": "running",
            "exit_status": null,
            "exit_reason": null,
            "scrollback_max_bytes": 1024,
            "dropped": {"dropped_output_bytes": 7, "scrollback_rows": 3},
            "output_offset": 90,
            "persisted_offset": null,
            "created_at": 1,
            "updated_at": 2,
            "ended_at": null,
        }))
        .unwrap()
    }

    #[test]
    fn a_terminal_prints_as_one_line_with_its_state_exit_offsets_and_drop_record() {
        let running = terminal();
        assert_eq!(
            terminal_line(&running),
            "terminal blk_t state=running exit=- reason=- size=24x80 output_offset=90 \
             persisted_offset=- dropped_output_bytes=7 scrollback_rows=3 session=ses_a \
             command=/bin/sh\\nx"
        );
        let exited = Terminal {
            state: TerminalState::Exited,
            exit_status: Some(TerminalExitStatus::Code { code: 7 }),
            exit_reason: Some(TerminalExitReason::ProcessExited),
            persisted_offset: Some(90),
            ..running.clone()
        };
        let line = terminal_line(&exited);
        assert!(
            line.starts_with(
                "terminal blk_t state=exited exit=code:7 reason=process_exited size=24x80 \
                 output_offset=90 persisted_offset=90 "
            ),
            "{line}"
        );
        let killed = Terminal {
            exit_status: Some(TerminalExitStatus::Signal { signal: 9 }),
            ..exited.clone()
        };
        assert!(terminal_line(&killed).contains(" exit=signal:9 "));
        let unknown = Terminal {
            exit_status: Some(TerminalExitStatus::Unknown),
            ..exited
        };
        assert!(terminal_line(&unknown).contains(" exit=unknown "));
    }

    fn event(event_type: &str, payload: Value) -> Event {
        Event {
            seq: 9,
            id: "evt_9".to_owned(),
            event_type: EventType::parse(event_type),
            subject_id: "blk_t".to_owned(),
            payload,
            recorded_at: 1,
        }
    }

    #[test]
    fn terminal_events_add_their_end_or_size_and_other_events_nothing() {
        assert_eq!(
            event_fields(&event(
                "terminal.exited",
                json!({
                    "state": "exited",
                    "exit_status": {"kind": "code", "code": 7},
                    "exit_reason": "process_exited",
                    "output_offset": 120,
                    "block_lifecycle": "exited",
                    "block_version": 2,
                })
            ))
            .as_deref(),
            Some("state=exited exit=code:7 reason=process_exited output_offset=120")
        );
        assert_eq!(
            event_fields(&event(
                "terminal.interrupted",
                json!({
                    "state": "interrupted",
                    "exit_status": null,
                    "exit_reason": "daemon_restart",
                    "output_offset": 4,
                })
            ))
            .as_deref(),
            Some("state=interrupted exit=- reason=daemon_restart output_offset=4")
        );
        assert_eq!(
            event_fields(&event(
                "terminal.exited",
                json!({"exit_status": {"kind": "core"}, "exit_reason": 3})
            ))
            .as_deref(),
            Some("state=unknown exit=unknown reason=unknown output_offset=unknown")
        );
        assert_eq!(
            event_fields(&event("terminal.resized", json!({"rows": 50, "cols": 132}))).as_deref(),
            Some("size=50x132")
        );
        assert_eq!(
            event_fields(&event("block.created", json!({"block_type": "terminal"}))),
            None
        );
    }

    fn cell(text: &str, style: TerminalCellStyle) -> TerminalCell {
        TerminalCell {
            text: text.to_owned(),
            style,
        }
    }

    fn screen() -> TerminalScreen {
        let plain = TerminalCellStyle::default();
        let red = TerminalCellStyle {
            fg: TerminalColor::Palette { index: 1 },
            bold: true,
            ..plain
        };
        let back = TerminalCellStyle {
            bg: TerminalColor::Rgb { r: 1, g: 2, b: 3 },
            ..plain
        };
        TerminalScreen {
            rows: 2,
            cols: 5,
            alternate: true,
            cursor: TerminalCursor { row: 1, col: 3 },
            cells: vec![
                vec![
                    cell("o", red),
                    cell("k", red),
                    cell("", plain),
                    cell("\u{1b}", plain),
                    cell("", plain),
                ],
                vec![
                    cell("界", plain),
                    cell("", plain),
                    cell("", back),
                    cell("", plain),
                    cell("", plain),
                ],
            ],
        }
    }

    #[test]
    fn a_snapshot_prints_its_header_and_rows_as_text_or_with_styles() {
        let snapshot = TerminalSnapshotResponse {
            terminal_id: "blk_t".to_owned(),
            state: TerminalState::Running,
            output_offset: 77,
            screen: screen(),
            scrollback: Some(vec!["$ make  ".to_owned(), "ok\u{7}".to_owned()]),
        };
        let mut out = Vec::new();
        write_snapshot(&mut out, &snapshot, false).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "screen blk_t state=running output_offset=77 rows=2 cols=5 cursor=1,3 \
             alternate=true history=2\n\
             $ make\n\
             ok\u{fffd}\n\
             ok \u{fffd}\n\
             界\n"
        );
        let mut out = Vec::new();
        write_snapshot(&mut out, &snapshot, true).unwrap();
        assert_eq!(
            String::from_utf8(out)
                .unwrap()
                .lines()
                .skip(3)
                .collect::<Vec<_>>(),
            [
                "\u{1b}[0;1;38;5;1mok\u{1b}[0m \u{fffd}",
                "界 \u{1b}[0;48;2;1;2;3m \u{1b}[0m",
            ]
        );
        assert_eq!(
            sgr(&TerminalCellStyle {
                italic: true,
                faint: true,
                underline: true,
                inverse: true,
                strikethrough: true,
                fg: TerminalColor::Unknown,
                ..TerminalCellStyle::default()
            }),
            "\u{1b}[0;2;3;4;7;9m"
        );
        assert_eq!(sgr(&TerminalCellStyle::default()), "\u{1b}[0m");
    }

    #[test]
    fn a_repaint_places_every_run_and_ends_at_the_cursor() {
        let painted = String::from_utf8(repaint(&screen())).unwrap();
        assert_eq!(
            painted,
            "\u{1b}[?1049h\u{1b}[0m\u{1b}[H\u{1b}[2J\
             \u{1b}[1;1H\u{1b}[0;1;38;5;1mok\
             \u{1b}[1;4H\u{1b}[0m\u{fffd}\
             \u{1b}[2;3H\u{1b}[0;48;2;1;2;3m \
             \u{1b}[2;1H\u{1b}[0m界\
             \u{1b}[0m\u{1b}[2;4H"
        );
        let normal = TerminalScreen {
            alternate: false,
            ..screen()
        };
        assert!(repaint(&normal).starts_with(b"\x1b[?1049l\x1b[0m\x1b[H\x1b[2J"));
    }

    #[test]
    fn the_alternate_screen_follows_the_last_switch_of_the_output() {
        assert!(alternate_after(b"x\x1b[?1049hy", false));
        assert!(!alternate_after(b"\x1b[?1049h..\x1b[?1049l", true));
        assert!(alternate_after(b"\x1b[?1049l..\x1b[?1049h", false));
        assert!(alternate_after(b"plain", true));
        assert!(!alternate_after(b"plain", false));
    }

    #[test]
    fn escapes_become_their_bytes_and_a_bad_one_is_refused() {
        assert_eq!(
            unescape(r"ls\r\x03\e[A\\\t\n\0\a\bé").unwrap(),
            b"ls\r\x03\x1b[A\\\t\n\0\x07\x08\xc3\xa9"
        );
        for bad in [r"\q", r"\x4", r"\xzz", "end\\"] {
            assert!(unescape(bad).is_err(), "{bad}");
        }
        assert_eq!(
            input_bytes(Some(r"a\r".to_owned()), false, false).unwrap(),
            br"a\r"
        );
    }

    #[test]
    fn an_env_flag_is_a_name_with_or_without_a_value() {
        let named = parse_env("PATH").unwrap();
        assert_eq!((named.name.as_str(), named.value), ("PATH", None));
        let valued = parse_env("LANG=C.UTF-8=x").unwrap();
        assert_eq!(
            (valued.name.as_str(), valued.value.as_deref()),
            ("LANG", Some("C.UTF-8=x"))
        );
        let empty = parse_env("EMPTY=").unwrap();
        assert_eq!(empty.value.as_deref(), Some(""));
        assert!(parse_env("=x").is_err());
        assert!(parse_env("").is_err());
    }
}
