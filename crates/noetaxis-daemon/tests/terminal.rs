//! The PTY host and its terminal emulation, on real `/bin/sh` children under
//! a multi-thread tokio runtime: spawn and read, a write the child acts on, a
//! resize the child itself reports from its `SIGWINCH` trap with the new
//! size, a signal that ends the child, the exit code of a child that ends on
//! its own, a snapshot of an alternate-screen program, taken after its first
//! reader left, that restores to the same screen cell for cell, and a
//! snapshot taken while the output stops inside an escape sequence.
//!
//! Every wait is on a marker read from the PTY or on the child's exit, with
//! the deadline of the support module; no fixed sleep gates an assertion.

mod terminal_support;

use noetaxis_daemon::terminal::pty::{Exit, Signal};
use noetaxis_daemon::terminal::snapshot::{Cell, CellStyle, Color, Cursor, Screen, Snapshot};
use noetaxis_daemon::terminal::{Size, TerminalHost};

use terminal_support::{SIZE, exit, read_until, sh};

#[tokio::test(flavor = "multi_thread")]
async fn spawn_and_read_the_childs_output() {
    let mut host = TerminalHost::spawn(sh("read go; printf 'hello from the child\\n'", SIZE))
        .await
        .unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();

    read_until(&mut output, b"hello from the child").await;
    assert_eq!(exit(&mut host).await, Exit::Code(0));
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn write_reaches_the_child_which_echoes_it() {
    let script = "read go; printf 'ready\\n'; read line; printf 'got[%s]\\n' \"$line\"";
    let mut host = TerminalHost::spawn(sh(script, SIZE)).await.unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"ready").await;

    host.write(b"ping\n").await.unwrap();

    // The terminal's own echo prints `ping`; only the child prints `got[ping]`.
    read_until(&mut output, b"got[ping]").await;
    assert_eq!(exit(&mut host).await, Exit::Code(0));
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resize_sends_sigwinch_and_the_child_reports_the_new_size() {
    // The trap runs only on SIGWINCH, and `stty size` asks the PTY itself.
    let script = "trap 'printf \"winch[%s]\\n\" \"$(stty size)\"' WINCH; \
                  read go; printf 'ready\\n'; while :; do read line; done";
    let mut host = TerminalHost::spawn(sh(script, SIZE)).await.unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"ready").await;

    let size = Size {
        rows: 30,
        cols: 100,
    };
    host.resize(size).await.unwrap();
    assert_eq!(host.size(), size);
    // `ready` shows that the shell printed it, not that it is already blocked
    // in `read`: a `SIGWINCH` that comes before only marks the trap pending,
    // and a pending trap runs once the next command, `read line`, returns.
    // This line makes it return; the trap alone prints the marker.
    host.write(b"\n").await.unwrap();

    read_until(&mut output, b"winch[30 100]").await;
    let screen = host.screen().await.unwrap();
    assert_eq!((screen.rows, screen.cols), (30, 100));
    assert_eq!(
        host.shutdown().await.unwrap(),
        Exit::Signal(Signal::Kill.number())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn signal_ends_the_child_with_a_signal_exit_status() {
    let script = "read go; printf 'ready\\n'; while :; do read line; done";
    let mut host = TerminalHost::spawn(sh(script, SIZE)).await.unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"ready").await;

    host.signal(Signal::Terminate).unwrap();

    assert_eq!(
        exit(&mut host).await,
        Exit::Signal(Signal::Terminate.number())
    );
    // A reaped child is not signaled again: its process ID may be reused.
    assert!(host.signal(Signal::Terminate).is_err());
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_exits_on_its_own_is_reaped_with_its_exit_code() {
    let mut host = TerminalHost::spawn(sh("read go; printf 'bye\\n'; exit 7", SIZE))
        .await
        .unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"bye").await;

    assert_eq!(exit(&mut host).await, Exit::Code(7));
    // Once reaped, waiting again and shutting down report the same exit.
    assert_eq!(exit(&mut host).await, Exit::Code(7));
    assert_eq!(host.shutdown().await.unwrap(), Exit::Code(7));
}

/// The alternate-screen program of the snapshot test: on a 10 by 40 PTY it
/// enters the alternate screen, draws four words at known cells, one of them
/// bold and red, fills the last column of the bottom row, parks the cursor
/// at row 6, column 12 (both counted from 1), prints nothing after and waits
/// on `read`.
const ALTERNATE_SCREEN_PROGRAM: &str = "read go; \
     printf '\\033[?1049h\\033[2;5Hnoetaxis\\033[3;3H\\033[1;31mred\\033[0m\
     \\033[4;1Hleft\\033[10;38Hend\\033[6;12H'; \
     read rest";

/// The bytes the program prints last.
const LAST_BYTES: &[u8] = b"\x1b[6;12H";

/// The screen the program draws, written from the program, not read from any
/// terminal.
fn expected_alternate_screen() -> Screen {
    let size = Size { rows: 10, cols: 40 };
    let mut cells = vec![vec![Cell::default(); usize::from(size.cols)]; usize::from(size.rows)];
    let mut put = |row: usize, col: usize, text: &str, style: CellStyle| {
        for (offset, character) in text.chars().enumerate() {
            cells[row][col + offset] = Cell {
                text: character.to_string(),
                style,
            };
        }
    };
    put(1, 4, "noetaxis", CellStyle::default());
    put(
        2,
        2,
        "red",
        CellStyle {
            fg: Color::Palette(1),
            bold: true,
            ..CellStyle::default()
        },
    );
    put(3, 0, "left", CellStyle::default());
    put(9, 37, "end", CellStyle::default());
    Screen {
        rows: size.rows,
        cols: size.cols,
        alternate: true,
        cursor: Cursor { row: 5, col: 11 },
        cells,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_after_the_first_reader_left_restores_the_alternate_screen_cell_for_cell() {
    let size = Size { rows: 10, cols: 40 };
    let mut host = TerminalHost::spawn(sh(ALTERNATE_SCREEN_PROGRAM, size))
        .await
        .unwrap();

    // The first reader sees the program's last bytes, then goes away.
    let mut first_reader = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    let seen = read_until(&mut first_reader, LAST_BYTES).await;
    assert!(
        seen.ends_with(LAST_BYTES),
        "output after the last bytes: {seen:?}"
    );
    drop(first_reader);

    let snapshot = host.snapshot().await.unwrap();
    let live = host.screen().await.unwrap();
    // Only the bytes travel: the restored terminal is a new one decoded from
    // them.
    let restored = Snapshot::from_bytes(snapshot.into_bytes())
        .restore()
        .unwrap();

    let expected = expected_alternate_screen();
    assert_eq!(live, expected, "the live terminal");
    assert_eq!(restored, live, "the restored terminal against the live one");
    assert_eq!(
        restored, expected,
        "the restored terminal against the program"
    );
    assert_eq!(
        host.shutdown().await.unwrap(),
        Exit::Signal(Signal::Kill.number())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_while_the_output_stops_inside_an_escape_sequence() {
    // The program stops after the first bytes of a cursor movement.
    let script = "read go; printf 'split\\033[3;'; read rest";
    let mut host = TerminalHost::spawn(sh(script, SIZE)).await.unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"split\x1b[3;").await;

    let snapshot = host.snapshot().await.unwrap();
    let live = host.screen().await.unwrap();

    // The terminal's echo of `go` is on the first row, the text on the next.
    assert_eq!(live.cursor, Cursor { row: 1, col: 5 });
    assert_eq!(snapshot.restore().unwrap(), live);
    assert_eq!(
        host.shutdown().await.unwrap(),
        Exit::Signal(Signal::Kill.number())
    );
}
