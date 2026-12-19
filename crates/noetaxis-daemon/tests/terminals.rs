//! Terminal blocks of a real `noetaxisd run` over its local listener: a
//! full-screen program's exact screen restored for a second client after
//! the first one disconnected; two attached clients receiving the same
//! bytes; a snapshot taken mid-output followed from its offset with every
//! byte once, ending at the terminal's screen; a client that does not keep
//! up told to take a new snapshot; a resize the process itself observes,
//! and the last of two clients' resizes winning; two clients' inputs each
//! written whole; a process that exits with a code and one ended by a
//! signal, each recorded with its event and its final screen readable;
//! bounded scrollback with its drop record and the bound of its files; and
//! output shaped like query results, events and escapes that makes nothing
//! but terminal events.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, on a port the operating system chose, and its
//! terminals' scripts print nothing a test waits for until the test wrote a
//! line to them.
//! Every wait is for a message, a response or a status the daemon reports,
//! polled until the harness deadline, never for a fixed time.

mod daemon_support;

#[path = "daemon_support/terminals.rs"]
mod terminal_support;

mod scratch_support;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;

use noetaxis_daemon::id::WorkspaceId;
use noetaxis_daemon::service::terminals::{SCREEN_FILE, screen_file_bound};
use noetaxis_daemon::store::Store;
use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    CreateSessionResponse, CreateWorkspaceResponse, ErrorCode, ListApprovalsResponse,
    ResizeTerminalResponse, SignalTerminalResponse, Snapshot, TerminalExitReason,
    TerminalExitStatus, TerminalInputRequest, TerminalInputResponse, TerminalServerMessage,
    TerminalState,
};
use serde_json::json;

use daemon_support::{Client, Daemon, websocket_handshake};
use scratch_support::Scratch;
use terminal_support::{
    ALTERNATE_SCREEN, Output, PARKED, Requests, create, expected_alternate_screen, key,
    screen_rows, sh, snapshot, status, wait_for_state, wait_persisted, wait_until,
};

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet, and its terminals start in `work`.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-terminals", test);
    fs::create_dir_all(dir.join("work")).unwrap();
    dir
}

/// One client with a workspace and an open session of its own.
struct Desk {
    client: Client,
    workspace_id: String,
    session_id: String,
}

impl Desk {
    fn open(daemon: &Daemon, name: &str) -> Self {
        let mut client = daemon.client();
        let workspace: CreateWorkspaceResponse = client
            .post(
                local::WORKSPACES_PATH,
                Some(&key("workspace")),
                &json!({ "name": name }).to_string(),
            )
            .json();
        let workspace_id = workspace.workspace.id;
        let session: CreateSessionResponse = client
            .post(
                &local::sessions_path(&workspace_id),
                Some(&key("session")),
                "{}",
            )
            .json();
        Self {
            client,
            workspace_id,
            session_id: session.session.id,
        }
    }

    /// The snapshot of the workspace.
    fn workspace(&mut self) -> Snapshot {
        self.client
            .get(&local::snapshot_path(&self.workspace_id))
            .json()
    }
}

/// Sends `bytes` to the terminal `id` as input under a fresh key.
fn input(client: &mut impl Requests, id: &str, bytes: &[u8]) -> TerminalInputResponse {
    client
        .post(
            &local::terminal_input_path(id),
            Some(&key("input")),
            &serde_json::to_string(&TerminalInputRequest::from_bytes(bytes)).unwrap(),
        )
        .json()
}

/// The `(type, subject_id)` of every event of the workspace `workspace_id`,
/// read from the store beside the daemon.
fn events(state_dir: &Path, workspace_id: &str) -> Vec<(String, String)> {
    Store::open(state_dir)
        .unwrap()
        .events(&WorkspaceId::parse(workspace_id).unwrap())
        .unwrap()
        .into_iter()
        .map(|event| (event.kind.as_str().to_owned(), event.subject_id))
        .collect()
}

/// Cross-device case: exact screen after disconnect.
/// Section 9 label: state recovery.
///
/// A full-screen program draws a styled screen while a first client follows
/// it; once that client disconnected, a second one attaches and the snapshot
/// it takes is the program's screen cell for cell, with every style, the
/// cursor and the alternate screen flag, while the process still runs and
/// has not redrawn.
#[test]
fn a_second_client_restores_the_exact_screen_after_the_first_disconnected() {
    let dir = scratch("exact-screen");
    let daemon = Daemon::start(&dir.join("state"));
    let mut first = Desk::open(&daemon, "exact");
    let terminal = create(
        &mut first.client,
        &first.session_id,
        &sh(ALTERNATE_SCREEN, &dir.join("work"), 10, 40),
    );
    let output_path = local::terminal_output_path(&terminal.id);

    // The output stream takes the local token like the event stream.
    assert_eq!(
        Client::connect(daemon.address(), None)
            .upgrade(&output_path)
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        websocket_handshake(daemon.address(), &output_path, Some(&bearer("wrong"))).status,
        401
    );

    let (mut output, following) = Output::local(&daemon, &terminal.id, 0);
    assert!(
        matches!(following, TerminalServerMessage::Following(ref answer) if answer.from == 0),
        "{following:?}"
    );
    input(&mut first.client, &terminal.id, b"go\n");
    let seen = output.read_until(PARKED);
    assert!(
        seen.ends_with(PARKED),
        "{:?}",
        String::from_utf8_lossy(&seen)
    );
    let reached = output.offset();
    // The first client is gone, its stream and its connection both.
    drop(output);
    drop(first);

    let mut second = daemon.client();
    let session = status(&mut second, &terminal.id).session_id;
    let attached = second.post(&local::attach_session_path(&session), None, "");
    assert_eq!(attached.status, 200, "{}", attached.body);
    let restored = snapshot(&mut second, &terminal.id, None);
    assert_eq!(restored.state, TerminalState::Running);
    assert_eq!(restored.output_offset, reached);
    assert_eq!(restored.screen, expected_alternate_screen());
    // Nothing was drawn since: the process still waits, and the offset is
    // where the first client stopped.
    let now = status(&mut second, &terminal.id);
    assert_eq!(now.state, TerminalState::Running);
    assert_eq!(now.output_offset, reached);
}

/// Cross-device case: identical output on two clients.
/// Section 9 label: continuation of running work.
///
/// Two clients attached to one terminal from its first byte receive
/// identical byte sequences at identical offsets, the whole output the
/// terminal reports.
#[test]
fn two_attached_clients_receive_identical_bytes() {
    let dir = scratch("identical");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "identical");
    // Exact line endings, as in `TWO_BURSTS`.
    let script = "read go; stty -onlcr; i=0; \
                  while [ $i -lt 2000 ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
                  printf 'done\\r\\n'; read rest";
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(script, &dir.join("work"), 24, 80),
    );
    let (mut one, _) = Output::local(&daemon, &terminal.id, 0);
    let (mut two, _) = Output::local(&daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");

    // Both clients read as the output comes, as attached clients do: one
    // left unread through the burst would fill its queue and be told to
    // take a new snapshot.
    let (first, second) = thread::scope(|scope| {
        let reading = scope.spawn(|| two.read_until(b"done\r\n"));
        (one.read_until(b"done\r\n"), reading.join().unwrap())
    });
    assert_eq!(first, second);
    assert_eq!(one.offset(), two.offset());
    assert_eq!(one.offset(), u64::try_from(first.len()).unwrap());
    assert!(first.ends_with(b"line 02000\r\ndone\r\n"));
    let now = wait_until(&mut desk.client, &terminal.id, "all output read", |now| {
        now.output_offset >= one.offset()
    });
    assert_eq!(now.output_offset, one.offset());
}

/// Prints `line 00001` to `line 02000`, waits for a line, prints `line
/// 02001` to `line 04000` and `end`, and waits.
///
/// Like every script here that prints a burst of lines, it turns the PTY's
/// line feed translation off with `stty -onlcr` and ends each line with
/// `\r\n` itself.
/// With the translation on, the PTY turns a line feed into a carriage
/// return and a line feed, and when its output queue fills between the two,
/// as it does when the daemon reads slower than a burst is printed, the
/// macOS kernel writes the carriage return again once there is room, so a
/// line may end in `\r\r\n`.
/// Without it, every byte the script prints is a byte of the output, and a
/// marker or a count of the output's bytes holds however fast it is read.
const TWO_BURSTS: &str = "read go; stty -onlcr; i=0; \
     while [ $i -lt 2000 ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
     read more; \
     while [ $i -lt 4000 ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
     printf 'end\\r\\n'; read rest";

/// The rows of a screen of `rows` rows that starts as `screen` with the
/// cursor at `cursor`, after the plain text `bytes`: printable ASCII, a
/// carriage return and a line feed that scrolls at the bottom row.
fn apply_plain(
    screen: Vec<String>,
    cursor: (usize, usize),
    bytes: &[u8],
) -> (Vec<String>, (usize, usize)) {
    let rows = screen.len();
    let mut screen: Vec<Vec<char>> = screen.iter().map(|row| row.chars().collect()).collect();
    let (mut row, mut col) = cursor;
    for byte in bytes {
        match byte {
            b'\r' => col = 0,
            b'\n' => {
                if row + 1 == rows {
                    screen.remove(0);
                    screen.push(Vec::new());
                } else {
                    row += 1;
                }
            }
            0x20..=0x7e => {
                let line = &mut screen[row];
                while line.len() <= col {
                    line.push(' ');
                }
                line[col] = char::from(*byte);
                col += 1;
            }
            other => panic!("not plain text: {other:#04x}"),
        }
    }
    let screen = screen
        .into_iter()
        .map(|row| row.into_iter().collect::<String>().trim_end().to_owned())
        .collect();
    (screen, (row, col))
}

/// Cross-device case: snapshot plus stream.
/// Section 9 label: state recovery.
///
/// A snapshot taken while the program prints, followed from the snapshot's
/// offset, yields every later byte exactly once, the bytes a reader from the
/// first byte saw after that offset, and the snapshot's screen with them is
/// the terminal's screen at the end.
#[test]
fn a_snapshot_taken_mid_output_and_the_stream_from_its_offset_end_at_the_terminals_screen() {
    let dir = scratch("snapshot-stream");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "snapshot");
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(TWO_BURSTS, &dir.join("work"), 24, 80),
    );
    let (mut reference, _) = Output::local(&daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");

    // The snapshot is taken while the first burst runs, or once it ended,
    // and always before the second, which only the line below releases.
    let mut everything = reference.read_until(b"line 00100");
    let taken = snapshot(&mut desk.client, &terminal.id, None);
    let offset = taken.output_offset;
    assert!(offset >= u64::try_from(everything.len()).unwrap());
    let (mut follower, following) = Output::local(&daemon, &terminal.id, offset);
    match following {
        TerminalServerMessage::Following(answer) => {
            assert_eq!(answer.from, offset);
            assert!(answer.output_offset >= offset);
        }
        other => panic!("expected following, got {other:?}"),
    }
    input(&mut desk.client, &terminal.id, b"more\n");

    // Each read fails on a frame that does not start where the one before
    // ended, so a gap or a duplicate on either stream fails here.
    // Both streams are read as the output comes, as attached clients do: one
    // left unread through the second burst would fill its queue and be told
    // to take a new snapshot.
    let followed = thread::scope(|scope| {
        let following = scope.spawn(|| follower.read_until(b"end\r\n"));
        everything.extend(reference.read_until(b"end\r\n"));
        following.join().unwrap()
    });
    let start = usize::try_from(offset).unwrap();
    assert!(start < everything.len(), "the output went on after it");
    assert_eq!(followed, everything[start..]);
    assert_eq!(follower.offset(), reference.offset());

    let end = snapshot(&mut desk.client, &terminal.id, None);
    assert_eq!(end.output_offset, follower.offset());
    let (rows, cursor) = apply_plain(
        screen_rows(&taken.screen),
        (
            usize::from(taken.screen.cursor.row),
            usize::from(taken.screen.cursor.col),
        ),
        &followed,
    );
    assert_eq!(rows, screen_rows(&end.screen));
    assert_eq!(
        cursor,
        (
            usize::from(end.screen.cursor.row),
            usize::from(end.screen.cursor.col)
        )
    );
    assert_eq!(screen_rows(&end.screen)[22], "end");
}

/// How many bytes the slow client test lets the program print before the
/// client reads again: more than the client's queue and the sockets hold.
const UNREAD_BYTES: u64 = 24 * 1024 * 1024;

/// Cross-device case: slow terminal client.
/// Section 9 label: state recovery.
///
/// A client that stops reading while the program prints fast is told to take
/// a new snapshot, after the bytes it was sent, with no gap; the terminal
/// goes on, and a new snapshot and a stream from its offset follow it again.
#[test]
fn a_client_that_does_not_keep_up_is_told_to_take_a_new_snapshot() {
    let dir = scratch("slow");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "slow");
    let script = "read go; \
                  yes 0123456789abcdefghijklmnopqrstuvwxyz | head -c 33554432; \
                  printf '\\ndone\\n'; read rest";
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(script, &dir.join("work"), 24, 80),
    );
    let (mut slow, _) = Output::local(&daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");
    wait_until(&mut desk.client, &terminal.id, "fast output", |now| {
        now.output_offset >= UNREAD_BYTES
    });

    let (bytes, messages, close) = slow.rest();
    let sent = u64::try_from(bytes.len()).unwrap();
    assert!(sent < UNREAD_BYTES, "{sent} bytes were sent");
    match messages.as_slice() {
        [TerminalServerMessage::ResnapshotRequired(answer)] => {
            assert!(answer.first_available_offset <= answer.output_offset);
            assert!(answer.output_offset >= sent);
        }
        other => panic!("expected resnapshot_required, got {other:?}"),
    }
    assert_eq!(close, (4001, "resnapshot_required".to_owned()));

    // The terminal went on: a new snapshot and its stream follow it.
    let now = wait_until(&mut desk.client, &terminal.id, "the whole output", |now| {
        now.output_offset > 33_554_432
    });
    assert_eq!(now.state, TerminalState::Running);
    let taken = snapshot(&mut desk.client, &terminal.id, None);
    let (mut again, following) = Output::local(&daemon, &terminal.id, taken.output_offset);
    assert!(
        matches!(following, TerminalServerMessage::Following(_)),
        "{following:?}"
    );
    input(&mut desk.client, &terminal.id, b"\n");
    let rest = again.read_until(b"\r\n");
    assert!(!rest.is_empty());
}

/// Reports each `SIGWINCH` with the size `stty size` reads from the
/// terminal; the trap runs once the `read` it interrupted returns.
const WINCH: &str = "trap 'printf \"winch[%s]\\n\" \"$(stty size)\"' WINCH; \
     read go; printf 'ready\\n'; while :; do read line; done";

/// Cross-device case: resize.
/// Section 9 label: continuation of running work.
///
/// A resize makes the process itself observe `SIGWINCH` and read the new
/// size from its terminal, records one `terminal.resized` event, and the
/// next snapshot has the new rows and columns; a resize to the same size
/// changes nothing.
#[test]
fn a_resize_reaches_the_process_and_the_next_snapshot() {
    let dir = scratch("resize");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "resize");
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(WINCH, &dir.join("work"), 24, 80),
    );
    let (mut output, _) = Output::local(&daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");
    output.read_until(b"ready\r\n");

    let body = json!({ "size": { "rows": 30, "cols": 100 } }).to_string();
    let resized: ResizeTerminalResponse = desk
        .client
        .post(&local::terminal_resize_path(&terminal.id), None, &body)
        .json();
    assert_eq!(
        (resized.terminal.size.rows, resized.terminal.size.cols),
        (30, 100)
    );
    let seq = resized.seq.unwrap();
    input(&mut desk.client, &terminal.id, b"\n");
    output.read_until(b"winch[30 100]");
    let taken = snapshot(&mut desk.client, &terminal.id, None);
    assert_eq!((taken.screen.rows, taken.screen.cols), (30, 100));
    assert_eq!(taken.screen.cells.len(), 30);
    assert!(taken.screen.cells.iter().all(|row| row.len() == 100));

    // The same size again records nothing.
    let again: ResizeTerminalResponse = desk
        .client
        .post(&local::terminal_resize_path(&terminal.id), None, &body)
        .json();
    assert_eq!(again.seq, None);
    let recorded = events(&state_dir, &desk.workspace_id);
    let resizes: Vec<&(String, String)> = recorded
        .iter()
        .filter(|(kind, _)| kind == "terminal.resized")
        .collect();
    assert_eq!(
        resizes,
        vec![&("terminal.resized".to_owned(), terminal.id.clone())]
    );
    assert_eq!(desk.workspace().seq, seq);
    // A size outside the bounds is refused.
    let refused = desk
        .client
        .post(
            &local::terminal_resize_path(&terminal.id),
            None,
            &json!({ "size": { "rows": 0, "cols": 100 } }).to_string(),
        )
        .error(400);
    assert_eq!(refused.code, ErrorCode::InvalidRequest);
}

/// Cross-device case: resize from two clients.
/// Section 9 label: continuation of running work.
///
/// When two clients ask for different sizes, the last resize the daemon
/// accepted is the terminal's size, in its record, in its snapshot and as
/// the process reads it, also when the two race.
#[test]
fn the_last_resize_of_two_clients_wins() {
    let dir = scratch("last-resize");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "last");
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(WINCH, &dir.join("work"), 24, 80),
    );
    let (mut output, _) = Output::local(&daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");
    output.read_until(b"ready\r\n");
    let resize = |client: &mut Client, rows: u16, cols: u16| -> ResizeTerminalResponse {
        client
            .post(
                &local::terminal_resize_path(&terminal.id),
                None,
                &json!({ "size": { "rows": rows, "cols": cols } }).to_string(),
            )
            .json()
    };

    // One after the other: the second wins.
    let mut other = daemon.client();
    resize(&mut desk.client, 30, 100);
    let last = resize(&mut other, 40, 120);
    assert_eq!(
        (last.terminal.size.rows, last.terminal.size.cols),
        (40, 120)
    );
    input(&mut desk.client, &terminal.id, b"\n");
    output.read_until(b"winch[40 120]");
    let taken = snapshot(&mut desk.client, &terminal.id, None);
    assert_eq!((taken.screen.rows, taken.screen.cols), (40, 120));

    // At once: whichever the daemon accepted last wins everywhere.
    let answers: Vec<ResizeTerminalResponse> = thread::scope(|scope| {
        let racers: Vec<_> = [(33, 90), (45, 130)]
            .into_iter()
            .map(|(rows, cols)| {
                let mut client = daemon.client();
                let resize = &resize;
                scope.spawn(move || resize(&mut client, rows, cols))
            })
            .collect();
        racers
            .into_iter()
            .map(|racer| racer.join().unwrap())
            .collect()
    });
    let winner = answers
        .iter()
        .max_by_key(|answer| answer.seq.unwrap())
        .unwrap()
        .terminal
        .size;
    let now = status(&mut desk.client, &terminal.id);
    assert_eq!(now.size, winner);
    let taken = snapshot(&mut desk.client, &terminal.id, None);
    assert_eq!(
        (taken.screen.rows, taken.screen.cols),
        (winner.rows, winner.cols)
    );
    input(&mut desk.client, &terminal.id, b"\n");
    output.read_until(format!("winch[{} {}]", winner.rows, winner.cols).as_bytes());
}

/// How many input requests each client sends in the input test.
const REQUESTS: usize = 20;

/// Cross-device case: input arbitration.
/// Section 9 label: continuation of running work.
///
/// Two clients that send input at once each have every request written
/// whole, its lines together and in its order, never mixed with the other's,
/// and every request arrives once, a retried one too.
#[test]
fn two_clients_inputs_each_arrive_whole() {
    let dir = scratch("input");
    let daemon = Daemon::start(&dir.join("state"));
    let mut desk = Desk::open(&daemon, "input");
    let script = "stty -echo; read go; printf 'ready\\n'; \
                  while read line; do [ \"$line\" = done ] && break; \
                  printf 'got[%s]\\n' \"$line\"; done; printf 'finished\\n'; read rest";
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(script, &dir.join("work"), 24, 80),
    );
    let (mut output, _) = Output::local(&daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");
    output.read_until(b"ready\r\n");

    // A request of client `who` is three lines naming the request and the
    // line, each padded to 150 bytes with the client's letter.
    let request = |who: char, number: usize| -> Vec<u8> {
        (1..=3)
            .flat_map(|line| {
                let head = format!("{who}{number:02}.{line}:");
                let pad = who
                    .to_ascii_uppercase()
                    .to_string()
                    .repeat(150 - head.len());
                format!("{head}{pad}\n").into_bytes()
            })
            .collect()
    };
    thread::scope(|scope| {
        for who in ['a', 'b'] {
            let mut client = daemon.client();
            let id = terminal.id.clone();
            let request = &request;
            scope.spawn(move || {
                for number in 0..REQUESTS {
                    let bytes = request(who, number);
                    let written = input(&mut client, &id, &bytes);
                    assert_eq!(written.written, u64::try_from(bytes.len()).unwrap());
                }
            });
        }
    });
    // A request retried with its key answers the first response and is not
    // written again; the key with other bytes is refused.
    let retried = |client: &mut Client, bytes: &[u8]| {
        client.post(
            &local::terminal_input_path(&terminal.id),
            Some("retried-input"),
            &serde_json::to_string(&TerminalInputRequest::from_bytes(bytes)).unwrap(),
        )
    };
    let first: TerminalInputResponse = retried(&mut desk.client, b"once\n").json();
    let again: TerminalInputResponse = retried(&mut daemon.client(), b"once\n").json();
    assert_eq!(again, first);
    let reused = retried(&mut desk.client, b"other\n").error(409);
    assert_eq!(reused.code, ErrorCode::IdempotencyKeyReused);
    input(&mut desk.client, &terminal.id, b"done\n");
    let printed = output.read_until(b"finished\r\n");
    let printed = String::from_utf8(printed).unwrap();
    let mut lines: Vec<&str> = printed
        .split("\r\n")
        .filter_map(|line| line.strip_prefix("got[")?.strip_suffix(']'))
        .collect();
    assert_eq!(lines.pop(), Some("once"));
    assert_eq!(lines.len(), 2 * REQUESTS * 3);
    let mut next = [0, 0];
    for chunk in lines.chunks(3) {
        let who = chunk[0].chars().next().unwrap();
        let slot = usize::from(who == 'b');
        for (index, line) in chunk.iter().enumerate() {
            let expected = String::from_utf8(request(who, next[slot])).unwrap();
            let expected = expected.lines().nth(index).unwrap();
            assert_eq!(*line, expected, "a request's lines in order and whole");
        }
        next[slot] += 1;
    }
    assert_eq!(next, [REQUESTS, REQUESTS]);
}

/// Cross-device case: process exit.
/// Section 9 label: state recovery.
///
/// A process that exits with a code, and one a client's signal ends, each
/// leaves `running` with its exit status and the reason `process_exited` in
/// its record and one `terminal.exited` event, its block `exited`, its
/// output stream sends the rest and `ended`, its final screen stays
/// readable, and later input, resize and signal are refused with
/// `terminal_not_running`.
#[test]
fn an_exit_by_code_and_by_signal_is_recorded_and_the_final_screen_stays_readable() {
    let dir = scratch("exit");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut desk = Desk::open(&daemon, "exit");

    let coded = create(
        &mut desk.client,
        &desk.session_id,
        &sh(
            "read go; printf 'bye\\n'; exit 7",
            &dir.join("work"),
            24,
            80,
        ),
    );
    let (mut output, _) = Output::local(&daemon, &coded.id, 0);
    input(&mut desk.client, &coded.id, b"go\n");
    let (bytes, messages, close) = output.rest();
    assert!(String::from_utf8_lossy(&bytes).contains("bye"));
    let final_offset = u64::try_from(bytes.len()).unwrap();
    match messages.as_slice() {
        [TerminalServerMessage::Ended(ended)] => {
            assert_eq!(ended.state, TerminalState::Exited);
            assert_eq!(
                ended.exit_status,
                Some(TerminalExitStatus::Code { code: 7 })
            );
            assert_eq!(ended.exit_reason, Some(TerminalExitReason::ProcessExited));
            assert_eq!(ended.output_offset, final_offset);
        }
        other => panic!("expected ended, got {other:?}"),
    }
    assert_eq!(close, (4007, "terminal_ended".to_owned()));
    let ended = wait_for_state(&mut desk.client, &coded.id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Code { code: 7 })
    );
    assert_eq!(ended.exit_reason, Some(TerminalExitReason::ProcessExited));
    assert_eq!(ended.output_offset, final_offset);
    assert_eq!(ended.persisted_offset, Some(final_offset));
    assert!(ended.ended_at.is_some());
    let last = snapshot(&mut desk.client, &coded.id, Some(10));
    assert_eq!(last.state, TerminalState::Exited);
    assert_eq!(last.output_offset, final_offset);
    assert_eq!(screen_rows(&last.screen)[..2], ["go", "bye"]);
    assert_eq!(last.scrollback, Some(Vec::new()));
    // A follow of the ended terminal from its final offset ends at once.
    let (mut late, following) = Output::local(&daemon, &coded.id, final_offset);
    assert!(
        matches!(following, TerminalServerMessage::Following(_)),
        "{following:?}"
    );
    let (bytes, messages, close) = late.rest();
    assert!(bytes.is_empty());
    assert!(
        matches!(messages.as_slice(), [TerminalServerMessage::Ended(_)]),
        "{messages:?}"
    );
    assert_eq!(close.0, 4007);

    let signalled = create(
        &mut desk.client,
        &desk.session_id,
        &sh(
            "read go; printf 'ready\\n'; while :; do read line; done",
            &dir.join("work"),
            24,
            80,
        ),
    );
    let (mut output, _) = Output::local(&daemon, &signalled.id, 0);
    input(&mut desk.client, &signalled.id, b"go\n");
    output.read_until(b"ready\r\n");
    let unknown = desk
        .client
        .post(
            &local::terminal_signal_path(&signalled.id),
            Some(&key("signal")),
            &json!({ "signal": "stop" }).to_string(),
        )
        .error(400);
    assert_eq!(unknown.code, ErrorCode::InvalidRequest);
    let sent: SignalTerminalResponse = desk
        .client
        .post(
            &local::terminal_signal_path(&signalled.id),
            Some(&key("signal")),
            &json!({ "signal": "terminate" }).to_string(),
        )
        .json();
    assert_eq!(sent.terminal.id, signalled.id);
    let ended = wait_for_state(&mut desk.client, &signalled.id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Signal { signal: 15 })
    );
    assert_eq!(ended.exit_reason, Some(TerminalExitReason::ProcessExited));
    let last = snapshot(&mut desk.client, &signalled.id, None);
    assert_eq!(screen_rows(&last.screen)[..2], ["go", "ready"]);

    for id in [&coded.id, &signalled.id] {
        let refused = desk
            .client
            .post(
                &local::terminal_input_path(id),
                Some(&key("late-input")),
                &serde_json::to_string(&TerminalInputRequest::from_bytes(b"x\n")).unwrap(),
            )
            .error(409);
        assert_eq!(refused.code, ErrorCode::TerminalNotRunning);
        let refused = desk
            .client
            .post(
                &local::terminal_resize_path(id),
                None,
                &json!({ "size": { "rows": 30, "cols": 90 } }).to_string(),
            )
            .error(409);
        assert_eq!(refused.code, ErrorCode::TerminalNotRunning);
        let refused = desk
            .client
            .post(
                &local::terminal_signal_path(id),
                Some(&key("late-signal")),
                &json!({ "signal": "kill" }).to_string(),
            )
            .error(409);
        assert_eq!(refused.code, ErrorCode::TerminalNotRunning);
    }

    let workspace = desk.workspace();
    let lifecycles: Vec<(&str, &str, u64)> = workspace
        .blocks
        .iter()
        .map(|block| {
            (
                block.block_type.as_str(),
                block.lifecycle.as_str(),
                block.version,
            )
        })
        .collect();
    assert_eq!(
        lifecycles,
        vec![("terminal", "exited", 2), ("terminal", "exited", 2)]
    );
    let recorded = events(&state_dir, &desk.workspace_id);
    let exits: Vec<&String> = recorded
        .iter()
        .filter(|(kind, _)| kind == "terminal.exited")
        .map(|(_, subject)| subject)
        .collect();
    assert_eq!(exits, vec![&coded.id, &signalled.id]);
}

/// The scrollback cap of the scrollback test, in bytes.
const SMALL_CAP: u64 = 65_536;

/// How many lines the scrollback test prints.
const SCROLLBACK_LINES: u64 = 20_000;

/// Cross-device case: bounded scrollback.
/// Section 9 label: state recovery.
///
/// With a small scrollback cap set by `noetaxisd run`, a program printing
/// far more than the cap keeps the newest history and drops the oldest, the
/// terminal's status reads the drop record, and the terminal's files in the
/// state directory stay within the documented bound.
#[test]
fn a_small_scrollback_cap_keeps_the_newest_history_and_bounds_the_files() {
    let dir = scratch("scrollback");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.args(["--terminal-scrollback-bytes", &SMALL_CAP.to_string()]);
    });
    let mut desk = Desk::open(&daemon, "scrollback");
    // Exact line endings, as in `TWO_BURSTS`, for the count below.
    let script = format!(
        "read go; stty -onlcr; i=0; \
         while [ $i -lt {SCROLLBACK_LINES} ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
         printf 'end\\r\\n'; read rest"
    );
    let mut body = sh(&script, &dir.join("work"), 24, 80);
    // A creation may not keep more than the daemon's cap.
    body["scrollback_max_bytes"] = json!(SMALL_CAP * 16);
    let terminal = create(&mut desk.client, &desk.session_id, &body);
    assert_eq!(terminal.scrollback_max_bytes, SMALL_CAP);
    input(&mut desk.client, &terminal.id, b"go\n");
    // The echo of `go`, with the PTY's CR LF, and every line and `end`, each
    // with the script's own.
    let total = 4 + SCROLLBACK_LINES * 12 + 5;
    let now = wait_persisted(&mut desk.client, &terminal.id, total);
    assert_eq!(now.output_offset, total);

    let taken = snapshot(&mut desk.client, &terminal.id, Some(1_000_000));
    assert_eq!(taken.output_offset, total);
    let history = taken.scrollback.unwrap();
    let rows = u64::try_from(history.len()).unwrap();
    assert!(rows > 0, "the newest history is kept");
    assert!(
        rows < SCROLLBACK_LINES / 2,
        "the oldest history is dropped: {rows} rows kept"
    );
    // The history is the newest lines, in order, right above the screen.
    let screen = screen_rows(&taken.screen);
    let first_on_screen: u64 = screen[0].trim_start_matches("line ").parse().unwrap();
    assert_eq!(screen[22], "end");
    let oldest = first_on_screen - rows;
    assert!(oldest > 1, "line 00001 is gone");
    let expected: Vec<String> = (oldest..first_on_screen)
        .map(|line| format!("line {line:05}"))
        .collect();
    assert_eq!(history, expected);

    // The drop record: the replay keeps the cap's last bytes, and the
    // history its rows.
    assert_eq!(now.dropped.dropped_output_bytes, total - SMALL_CAP);
    assert_eq!(now.dropped.scrollback_rows, rows);
    let refused = Output::local(&daemon, &terminal.id, 0).1;
    match refused {
        TerminalServerMessage::ResnapshotRequired(answer) => {
            assert_eq!(answer.first_available_offset, total - SMALL_CAP);
            assert_eq!(answer.output_offset, total);
        }
        other => panic!("expected resnapshot_required, got {other:?}"),
    }

    // The terminal's directory holds its screen alone, owner-only, within
    // the bound.
    let own = state_dir.join("terminals").join(&terminal.id);
    let names: BTreeSet<String> = fs::read_dir(&own)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, BTreeSet::from([SCREEN_FILE.to_owned()]));
    let file = fs::metadata(own.join(SCREEN_FILE)).unwrap();
    assert!(
        file.len() <= screen_file_bound(SMALL_CAP, 24, 80),
        "the screen file takes {} bytes",
        file.len()
    );
    assert_eq!(file.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(&own).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

/// Cross-device case: terminal output is never a structured result.
/// Section 9 label: continuation of running work.
///
/// A terminal that prints text shaped like a query result, an event of the
/// stream, an artifact and an approval, with escape sequences among them,
/// makes no query, artifact, Table block, approval or event but the
/// terminal's own, and none of its output reaches the daemon's stdout or
/// log.
#[test]
fn output_shaped_like_results_and_events_creates_nothing_but_terminal_events() {
    let dir = scratch("never-structured");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.args(["--log-level", "trace"]);
    });
    let mut desk = Desk::open(&daemon, "never");
    let before = desk.workspace();
    let script = "read go; \
         printf '{\"seq\":99,\"id\":\"evt_01jfz8m7r1n5c2h3k4p5q6r7s8\",\"type\":\"query.completed\",\
\"subject_id\":\"qry_01jfz8m7r1n5c2h3k4p5q6r7s8\",\"payload\":{},\"recorded_at\":1}\\n'; \
         printf '{\"type\":\"event\",\"event\":{\"type\":\"artifact.created\"}}\\n'; \
         printf '| id | name  |\\n|----|-------|\\n| 1  | shaped-row |\\n'; \
         printf '{\"query\":{\"state\":\"completed\"},\"artifact\":{\"row_count\":1}}\\n'; \
         printf 'approval.requested apr_01jfz8m7r1n5c2h3k4p5q6r7s8\\n'; \
         printf '\\033]0;title\\007\\033[31mred\\033[0m\\033[6n\\033[c\\n'; \
         printf 'printed-marker\\n'; exit 0";
    let terminal = create(
        &mut desk.client,
        &desk.session_id,
        &sh(script, &dir.join("work"), 24, 80),
    );
    let (mut output, _) = Output::local(&daemon, &terminal.id, 0);
    input(&mut desk.client, &terminal.id, b"go\n");
    let (bytes, _, close) = output.rest();
    assert!(String::from_utf8_lossy(&bytes).contains("printed-marker"));
    assert_eq!(close.0, 4007);
    wait_for_state(&mut desk.client, &terminal.id, TerminalState::Exited);

    let after = desk.workspace();
    assert!(after.queries.is_empty(), "{:?}", after.queries);
    assert!(after.artifacts.is_empty(), "{:?}", after.artifacts);
    let blocks: Vec<(&str, &str)> = after
        .blocks
        .iter()
        .map(|block| (block.id.as_str(), block.block_type.as_str()))
        .collect();
    assert_eq!(blocks, vec![(terminal.id.as_str(), "terminal")]);
    assert_eq!(after.sources, before.sources);
    let approvals: ListApprovalsResponse = desk
        .client
        .get(&local::approvals_path(&desk.workspace_id))
        .json();
    assert!(approvals.approvals.is_empty());
    let recorded = events(&state_dir, &desk.workspace_id);
    let since: Vec<(&str, &str)> = recorded[usize::try_from(before.seq).unwrap()..]
        .iter()
        .map(|(kind, subject)| (kind.as_str(), subject.as_str()))
        .collect();
    assert_eq!(
        since,
        vec![
            ("block.created", terminal.id.as_str()),
            ("terminal.exited", terminal.id.as_str()),
        ]
    );

    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    for printed in [
        "printed-marker",
        "shaped-row",
        "evt_01jfz8m7r1n5c2h3k4p5q6r7s8",
    ] {
        assert!(!stopped.stderr.contains(printed), "{printed} in the log");
    }
    // The log of the run is not empty, so the scan above read something.
    assert!(
        stopped.stderr.contains("terminal created"),
        "{}",
        stopped.stderr
    );

    // Restarted, the daemon serves the same workspace, the terminal's end
    // and nothing made of its output.
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let restarted: Snapshot = client.get(&local::snapshot_path(&desk.workspace_id)).json();
    assert_eq!(restarted.blocks, after.blocks);
    assert!(restarted.queries.is_empty() && restarted.artifacts.is_empty());
    let shown = status(&mut client, &terminal.id);
    assert_eq!(shown.state, TerminalState::Exited);
}
