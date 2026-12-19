//! Terminals of a real `noetaxisd run`, for the tests of terminal blocks.
//!
//! [`create`] creates a terminal through any client that sends requests
//! ([`Requests`]), the harness's [`Client`] over TCP or a TLS client of the
//! remote listener; [`sh`] is the body of a `/bin/sh -c` terminal whose only
//! variable is `PATH`.
//! [`wait_until`] waits for a terminal's status to satisfy a condition by
//! polling it every [`POLL_INTERVAL`] until [`DEADLINE`], so a test waits
//! for a state ([`wait_for_state`]) or a persisted screen
//! ([`wait_persisted`]) the daemon reports, never for a fixed time.
//! [`Output`] is one output stream of a terminal, over any blocking stream,
//! whose reads wait at most [`DEADLINE`] and fail on a frame that does not
//! start where the one before ended, so a gap or a duplicate fails a test;
//! [`Output::read_until`] follows it to a marker.
//! [`ALTERNATE_SCREEN`] is a full-screen program with styled cells, and
//! [`expected_alternate_screen`] the screen it draws, written cell by cell
//! with [`blank_screen`] and [`put`] to compare with the screen of a
//! snapshot; [`screen_rows`] rebuilds the text of a snapshot's screen row by
//! row.
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary of terminals includes it with
//! `#[path = "daemon_support/terminals.rs"] mod terminal_support;` beside
//! `mod daemon_support;` at its root, and uses all of it.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_protocol::local::{self, AUTHORIZATION_HEADER, bearer};
use noetaxis_protocol::{
    CreateTerminalResponse, OutputFrame, ShowTerminalResponse, Terminal, TerminalCell,
    TerminalCellStyle, TerminalColor, TerminalCursor, TerminalScreen, TerminalServerMessage,
    TerminalSnapshotResponse, TerminalState,
};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use crate::daemon_support::{Client, DEADLINE, Daemon, Reply};

/// How long a poll of a terminal pauses before it reads the status again.
pub const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The `PATH` of every terminal of [`sh`].
pub const PATH: &str = "/usr/bin:/bin";

/// The idempotency keys this process made so far.
static KEYS: AtomicU64 = AtomicU64::new(0);

/// A fresh idempotency key that names what it is for.
pub fn key(purpose: &str) -> String {
    format!("{purpose}-{}", KEYS.fetch_add(1, Ordering::Relaxed))
}

/// A client that sends requests to a daemon.
pub trait Requests {
    /// `GET path`.
    fn get(&mut self, path: &str) -> Reply;
    /// `POST path` with the JSON body `body` and, when given, the
    /// idempotency key `key`.
    fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply;
}

impl Requests for Client {
    fn get(&mut self, path: &str) -> Reply {
        Client::get(self, path)
    }

    fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply {
        Client::post(self, path, key, body)
    }
}

/// The body that creates a `/bin/sh -c script` terminal of `rows` by `cols`
/// in the directory `dir`, with `PATH` as its only variable.
pub fn sh(script: &str, dir: &Path, rows: u16, cols: u16) -> Value {
    json!({
        "command": "/bin/sh",
        "args": ["-c", script],
        "working_directory": dir.display().to_string(),
        "env": [{ "name": "PATH", "value": PATH }],
        "size": { "rows": rows, "cols": cols },
    })
}

/// Creates the terminal of the creation body `body` in the session
/// `session_id`, which must succeed, and answers it.
pub fn create(client: &mut impl Requests, session_id: &str, body: &Value) -> Terminal {
    let created: CreateTerminalResponse = client
        .post(
            &local::terminals_path(session_id),
            Some(&key("terminal")),
            &body.to_string(),
        )
        .json();
    assert!(created.terminal.id.starts_with("blk_"), "{created:?}");
    assert_eq!(created.terminal.state, TerminalState::Running);
    created.terminal
}

/// The terminal `id` as it stands.
pub fn status(client: &mut impl Requests, id: &str) -> Terminal {
    let shown: ShowTerminalResponse = client.get(&local::terminal_path(id)).json();
    shown.terminal
}

/// The snapshot of the terminal `id`, with at most `scrollback` rows of
/// history when given.
pub fn snapshot(
    client: &mut impl Requests,
    id: &str,
    scrollback: Option<u64>,
) -> TerminalSnapshotResponse {
    let path = match scrollback {
        Some(rows) => local::terminal_snapshot_uri(id, rows),
        None => local::terminal_snapshot_path(id),
    };
    client.get(&path).json()
}

/// The terminal `id` once its status satisfies `reached`, polled until
/// [`DEADLINE`]; `what` names the wait in its failure.
pub fn wait_until(
    client: &mut impl Requests,
    id: &str,
    what: &str,
    reached: impl Fn(&Terminal) -> bool,
) -> Terminal {
    let started = Instant::now();
    loop {
        let terminal = status(client, id);
        if reached(&terminal) {
            return terminal;
        }
        assert!(
            started.elapsed() < DEADLINE,
            "terminal {id} did not reach {what} within {DEADLINE:?}: {terminal:?}"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

/// The terminal `id` once it is in `state`.
pub fn wait_for_state(client: &mut impl Requests, id: &str, state: TerminalState) -> Terminal {
    wait_until(client, id, state.as_str(), |terminal| {
        terminal.state == state
    })
}

/// The terminal `id` once the daemon persisted its screen at its output
/// offset of at least `offset`, with nothing written after it.
pub fn wait_persisted(client: &mut impl Requests, id: &str, offset: u64) -> Terminal {
    wait_until(client, id, "a persisted screen", |terminal| {
        terminal.output_offset >= offset
            && terminal.persisted_offset == Some(terminal.output_offset)
    })
}

/// A blocking stream an [`Output`] reads and writes.
pub trait Stream: Read + Write + Send {}

impl<T: Read + Write + Send> Stream for T {}

/// What an [`Output`] received.
#[derive(Debug)]
pub enum Received {
    /// Output bytes from the offset after the previous ones.
    Bytes(Vec<u8>),
    /// A control message.
    Message(TerminalServerMessage),
    /// The daemon closed the stream with this code and reason.
    Closed(u16, String),
}

/// One output stream of a terminal.
pub struct Output {
    socket: WebSocket<Box<dyn Stream>>,
    /// The offset of the next byte, where the next frame must start.
    next: u64,
}

impl Output {
    /// Follows the output of the terminal `id` of `daemon` on its local
    /// listener from the offset `from`, and answers the first message.
    pub fn local(daemon: &Daemon, id: &str, from: u64) -> (Self, TerminalServerMessage) {
        let url = format!(
            "ws://{}{}",
            daemon.address(),
            local::terminal_output_path(id)
        );
        let stream = TcpStream::connect(daemon.address()).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        Self::follow(&url, stream, &bearer(daemon.token()), from)
    }

    /// Opens the output stream `url` over `stream` with the `Authorization`
    /// value `authorization`, sends a follow from `from`, and answers the
    /// first message.
    pub fn follow(
        url: &str,
        stream: impl Stream + 'static,
        authorization: &str,
        from: u64,
    ) -> (Self, TerminalServerMessage) {
        let mut request = url.into_client_request().unwrap();
        request.headers_mut().insert(
            AUTHORIZATION_HEADER,
            HeaderValue::from_str(authorization).unwrap(),
        );
        let stream: Box<dyn Stream> = Box::new(stream);
        let (socket, response) = tungstenite::client(request, stream)
            .unwrap_or_else(|error| panic!("the WebSocket handshake of {url} failed: {error}"));
        assert_eq!(response.status().as_u16(), 101);
        let mut output = Self { socket, next: from };
        output
            .socket
            .send(Message::text(
                json!({ "type": "follow", "versions": [1], "from": from }).to_string(),
            ))
            .unwrap();
        match output.receive() {
            Received::Message(message) => (output, message),
            other => panic!("expected the answer to the follow, got {other:?}"),
        }
    }

    /// The offset of the next byte.
    pub fn offset(&self) -> u64 {
        self.next
    }

    /// The next thing the stream carries; a frame that does not start at
    /// [`Output::offset`] fails.
    pub fn receive(&mut self) -> Received {
        loop {
            match self.socket.read() {
                Ok(Message::Binary(frame)) => {
                    let frame = OutputFrame::decode(&frame).unwrap();
                    assert_eq!(
                        frame.start, self.next,
                        "a frame that does not start where the one before ended"
                    );
                    assert!(!frame.bytes.is_empty(), "an empty frame");
                    self.next = frame.end();
                    return Received::Bytes(frame.bytes.to_vec());
                }
                Ok(Message::Text(text)) => {
                    return Received::Message(
                        serde_json::from_str(text.as_str())
                            .unwrap_or_else(|error| panic!("{error}: {}", text.as_str())),
                    );
                }
                Ok(Message::Close(frame)) => {
                    let frame = frame.unwrap_or_else(|| panic!("a close frame without a code"));
                    return Received::Closed(
                        u16::from(frame.code),
                        frame.reason.as_str().to_owned(),
                    );
                }
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Err(error) => panic!("no output within {DEADLINE:?}: {error}"),
            }
        }
    }

    /// Reads output until what it read holds `marker`, and answers all of
    /// it; anything but output fails.
    pub fn read_until(&mut self, marker: &[u8]) -> Vec<u8> {
        let mut seen: Vec<u8> = Vec::new();
        loop {
            match self.receive() {
                Received::Bytes(bytes) => {
                    let from = seen.len().saturating_sub(marker.len());
                    seen.extend_from_slice(&bytes);
                    if seen[from..]
                        .windows(marker.len())
                        .any(|window| window == marker)
                    {
                        return seen;
                    }
                }
                other => panic!(
                    "expected output up to {:?}, got {other:?} after {:?}",
                    String::from_utf8_lossy(marker),
                    String::from_utf8_lossy(&seen)
                ),
            }
        }
    }

    /// Reads the stream to its close, and answers the output, the messages
    /// in order and the close's code and reason.
    pub fn rest(&mut self) -> (Vec<u8>, Vec<TerminalServerMessage>, (u16, String)) {
        let (mut bytes, mut messages) = (Vec::new(), Vec::new());
        loop {
            match self.receive() {
                Received::Bytes(more) => bytes.extend(more),
                Received::Message(message) => messages.push(message),
                Received::Closed(code, reason) => return (bytes, messages, (code, reason)),
            }
        }
    }
}

/// The program of the exact screen tests, on a 10 by 40 terminal: it enters
/// the alternate screen, draws words at known cells in several styles,
/// parks the cursor at row 6, column 12 (both counted from 1), prints
/// nothing after and waits on `read`; given a line, it leaves the alternate
/// screen, prints `bye` and ends.
pub const ALTERNATE_SCREEN: &str = "read go; \
     printf '\\033[?1049h\\033[2;5Hnoetaxis\\033[3;3H\\033[1;31mred\\033[0m\
     \\033[4;1H\\033[4;42mleft\\033[0m\\033[5;10H\\033[7;3mrev\\033[0m\
     \\033[6;2H\\033[38;2;255;135;0mrgb\\033[0m\\033[10;38Hend\\033[6;12H'; \
     read rest; printf '\\033[?1049lbye\\n'";

/// The bytes [`ALTERNATE_SCREEN`] prints last before it waits.
pub const PARKED: &[u8] = b"\x1b[6;12H";

/// The screen [`ALTERNATE_SCREEN`] draws, written from the program, not read
/// from any terminal.
pub fn expected_alternate_screen() -> TerminalScreen {
    let mut screen = blank_screen(10, 40, true, (5, 11));
    let plain = TerminalCellStyle::default();
    put(&mut screen, 1, 4, "noetaxis", plain);
    put(
        &mut screen,
        2,
        2,
        "red",
        TerminalCellStyle {
            fg: TerminalColor::Palette { index: 1 },
            bold: true,
            ..plain
        },
    );
    put(
        &mut screen,
        3,
        0,
        "left",
        TerminalCellStyle {
            bg: TerminalColor::Palette { index: 2 },
            underline: true,
            ..plain
        },
    );
    put(
        &mut screen,
        4,
        9,
        "rev",
        TerminalCellStyle {
            inverse: true,
            italic: true,
            ..plain
        },
    );
    put(
        &mut screen,
        5,
        1,
        "rgb",
        TerminalCellStyle {
            fg: TerminalColor::Rgb {
                r: 255,
                g: 135,
                b: 0,
            },
            ..plain
        },
    );
    put(&mut screen, 9, 37, "end", plain);
    screen
}

/// A screen of `rows` by `cols` cells with no text in the default style,
/// with the alternate screen active or not and the cursor at `cursor`, row
/// and column from 0.
pub fn blank_screen(rows: u16, cols: u16, alternate: bool, cursor: (u16, u16)) -> TerminalScreen {
    TerminalScreen {
        rows,
        cols,
        alternate,
        cursor: TerminalCursor {
            row: cursor.0,
            col: cursor.1,
        },
        cells: vec![vec![TerminalCell::default(); usize::from(cols)]; usize::from(rows)],
    }
}

/// Writes `text`, one character a cell, in `style` from the cell at `row`
/// and `col` of `screen`.
pub fn put(
    screen: &mut TerminalScreen,
    row: usize,
    col: usize,
    text: &str,
    style: TerminalCellStyle,
) {
    for (offset, character) in text.chars().enumerate() {
        screen.cells[row][col + offset] = TerminalCell {
            text: character.to_string(),
            style,
        };
    }
}

/// The text of every row of `screen`, a cell with no text read as a space
/// and the spaces at the end of a row removed.
pub fn screen_rows(screen: &TerminalScreen) -> Vec<String> {
    screen
        .cells
        .iter()
        .map(|row| {
            let text: String = row
                .iter()
                .map(|cell| {
                    if cell.text.is_empty() {
                        " "
                    } else {
                        cell.text.as_str()
                    }
                })
                .collect();
            text.trim_end().to_owned()
        })
        .collect()
}
