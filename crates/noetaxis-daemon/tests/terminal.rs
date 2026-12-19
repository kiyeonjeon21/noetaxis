//! The PTY host and its terminal emulation, on real children, `/bin/sh`
//! scripts but for the environment test, under a multi-thread tokio
//! runtime: spawn and read, a write the child acts on, a resize the child
//! itself reports from its `SIGWINCH` trap with the new size, a signal that
//! ends the child, a resize and a signal that do not wait for a write the
//! child leaves unread, which ends with the child, the exit code of a child
//! that ends on its own, a snapshot of an alternate-screen program, taken
//! after its first reader left, that restores to the same screen cell for
//! cell, and a snapshot taken while the output stops inside an escape
//! sequence.
//! Then the output offsets and the replay: a snapshot taken mid-output and
//! the output followed from its offset holding every later byte exactly
//! once, an offset older than the replay ring refused with the drop
//! reported, and a reader that fell behind the live chunks catching up from
//! the ring, or told it lagged once the ring dropped what it needs; the
//! terminal's answers to cursor position queries read by the
//! child that asked; the whole output of a child that ends at once, read
//! once it was reaped; a child with only the environment, working directory
//! and descriptors it was given; a small scrollback cap dropping the oldest
//! history; and the version of the linked libghostty-vt.
//!
//! Every wait is on a marker read from the PTY, on the end of the output or
//! on the child's exit, with the deadline of the support module; no fixed
//! sleep gates an assertion.

mod terminal_support;

use std::collections::BTreeSet;
use std::fs;

use noetaxis_daemon::terminal::emulator::{OUTPUT_CHUNKS, OutputError, Subscription};
use noetaxis_daemon::terminal::pty::{Exit, PtyCommand, PtyError, Signal};
use noetaxis_daemon::terminal::snapshot::{Cell, CellStyle, Color, Cursor, Screen, Snapshot};
use noetaxis_daemon::terminal::{HostOptions, Size, TerminalError, TerminalHost, emulator_version};
use tokio::time::timeout;

use terminal_support::{DEADLINE, SIZE, exit, read_until, sh, spawn};

#[tokio::test(flavor = "multi_thread")]
async fn spawn_and_read_the_childs_output() {
    let mut host = spawn(sh("read go; printf 'hello from the child\\n'", SIZE)).await;
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();

    read_until(&mut output, b"hello from the child").await;
    assert_eq!(exit(&mut host).await, Exit::Code(0));
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn write_reaches_the_child_which_echoes_it() {
    let script = "read go; printf 'ready\\n'; read line; printf 'got[%s]\\n' \"$line\"";
    let mut host = spawn(sh(script, SIZE)).await;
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
    let mut host = spawn(sh(script, SIZE)).await;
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
    let screen = host.screen().await.unwrap().value;
    assert_eq!((screen.rows, screen.cols), (30, 100));
    assert_eq!(
        host.shutdown().await.unwrap(),
        Exit::Signal(Signal::Kill.number())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn signal_ends_the_child_with_a_signal_exit_status() {
    let script = "read go; printf 'ready\\n'; while :; do read line; done";
    let mut host = spawn(sh(script, SIZE)).await;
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
async fn a_resize_and_a_signal_do_not_wait_for_a_write_the_child_leaves_unread() {
    // In raw mode the child reads 16 bytes, then never reads again.
    let script = "read go; stty raw -echo; printf 'ready\\n'; \
                  dd bs=1 count=16 of=/dev/null 2>/dev/null; \
                  printf 'consumed\\n'; exec sleep 1000";
    let mut host = spawn(sh(script, SIZE)).await;
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"ready").await;

    // More than the PTY's input buffer (1022 bytes on macOS 26, 18432 on
    // Linux 6, in raw mode): once the child read its 16 bytes, the rest of
    // this write waits for good, holding the writer's lock.
    let writer = host.writer();
    let unread = tokio::spawn(async move { writer.write(&vec![b'a'; 65_536]).await });
    read_until(&mut output, b"consumed").await;

    let size = Size {
        rows: 30,
        cols: 100,
    };
    timeout(DEADLINE, host.resize(size))
        .await
        .expect("the resize waited for the unread write")
        .unwrap();
    assert_eq!(host.size(), size);
    let screen = host.screen().await.unwrap().value;
    assert_eq!((screen.rows, screen.cols), (30, 100));

    host.signal(Signal::Kill).unwrap();
    assert_eq!(exit(&mut host).await, Exit::Signal(Signal::Kill.number()));
    // The write ends with the child, which can never read it.
    let written = timeout(DEADLINE, unread)
        .await
        .expect("the unread write outlived the child")
        .unwrap();
    assert!(
        matches!(written, Err(PtyError::Reaped | PtyError::Closed)),
        "{written:?}"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_exits_on_its_own_is_reaped_with_its_exit_code() {
    let mut host = spawn(sh("read go; printf 'bye\\n'; exit 7", SIZE)).await;
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"bye").await;

    assert_eq!(exit(&mut host).await, Exit::Code(7));
    // Once reaped, waiting again and shutting down report the same exit.
    assert_eq!(exit(&mut host).await, Exit::Code(7));
    assert_eq!(host.shutdown().await.unwrap(), Exit::Code(7));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_whole_output_of_a_child_that_ends_at_once_is_read_once_it_was_reaped() {
    // Nothing gates the output: the child may print and end before the host
    // read a byte, which on macOS would discard what it wrote unless the
    // host kept the PTY's terminal side open until it reaped the child.
    let mut host = spawn(sh("printf 'quick\\n'; exit 4", SIZE)).await;
    assert_eq!(exit(&mut host).await, Exit::Code(4));
    host.output_ended().await;

    let screen = host.screen().await.unwrap();
    assert_eq!(screen.offset, 7);
    let top: String = screen.value.cells[0]
        .iter()
        .map(|cell| cell.text.as_str())
        .collect();
    assert_eq!(top, "quick");
    let printed = read_to_end(&mut host.subscribe_from(0).unwrap()).await;
    assert_eq!(printed, b"quick\r\n");
    // The output ended, so there is nothing live to follow.
    assert!(host.subscribe().is_err());
    assert_eq!(host.shutdown().await.unwrap(), Exit::Code(4));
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
    let host = spawn(sh(ALTERNATE_SCREEN_PROGRAM, size)).await;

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
    // Nothing was printed in between, so both hold the output up to the
    // same offset, the end of what the reader saw.
    assert_eq!(snapshot.offset, live.offset);
    assert_eq!(snapshot.offset, host.output_position().total);
    let live = live.value;
    // Only the bytes travel: the restored terminal is a new one decoded from
    // them.
    let restored = Snapshot::from_bytes(snapshot.value.into_bytes())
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
    let host = spawn(sh(script, SIZE)).await;
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"split\x1b[3;").await;

    let snapshot = host.snapshot().await.unwrap().value;
    let live = host.screen().await.unwrap().value;

    // The terminal's echo of `go` is on the first row, the text on the next.
    assert_eq!(live.cursor, Cursor { row: 1, col: 5 });
    assert_eq!(snapshot.restore().unwrap(), live);
    assert_eq!(
        host.shutdown().await.unwrap(),
        Exit::Signal(Signal::Kill.number())
    );
}

/// Reads `output` until it ends, checking that every chunk starts where the
/// one before ended, and returns all of it.
async fn read_to_end(output: &mut Subscription) -> Vec<u8> {
    let mut seen = Vec::new();
    let reading = async {
        loop {
            let expected = output.offset();
            match output.recv().await.unwrap() {
                Some(chunk) => {
                    assert_eq!(chunk.offset, expected, "a chunk out of sequence");
                    seen.extend_from_slice(&chunk.bytes);
                }
                None => return,
            }
        }
    };
    if timeout(DEADLINE, reading).await.is_err() {
        panic!(
            "the output did not end within {DEADLINE:?}; it was {:?}",
            String::from_utf8_lossy(&seen)
        );
    }
    seen
}

/// Prints `line 00001` to `line 02000`, waits for a line, prints `line
/// 02001` to `line 04000` and `end`, and waits.
///
/// Like every script here that prints a burst of lines, it turns the PTY's
/// line feed translation off with `stty -onlcr` and ends each line with
/// `\r\n` itself.
/// With the translation on, the PTY turns a line feed into a carriage
/// return and a line feed, and when its output queue fills between the two,
/// as it does when the host reads slower than a burst is printed, the macOS
/// kernel writes the carriage return again once there is room, so a line
/// may end in `\r\r\n`.
/// Without it, every byte the script prints is a byte of the output, and a
/// marker or a count of the output's bytes holds however fast it is read.
const TWO_BURSTS: &str = "read go; stty -onlcr; i=0; \
     while [ $i -lt 2000 ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
     read more; \
     while [ $i -lt 4000 ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
     printf 'end\\r\\n'; read rest";

/// The last bytes of [`TWO_BURSTS`] and of the other scripts that print a
/// burst of lines and then `end`.
const END: &[u8] = b"end\r\n";

#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_taken_mid_output_and_the_output_from_its_offset_hold_every_later_byte_once() {
    let host = spawn(sh(TWO_BURSTS, SIZE)).await;
    // The reference reader has the whole output from its first byte on.
    let mut reference = host.subscribe_from(0).unwrap();
    assert_eq!(reference.offset(), 0);
    host.write(b"go\n").await.unwrap();

    // The snapshot is taken while the first burst runs, or once it ended,
    // and always before the second, which only the line below releases.
    let mut everything = read_until(&mut reference, b"line 00100").await;
    let snapshot = host.snapshot().await.unwrap();
    let offset = snapshot.offset;
    assert!(
        offset >= u64::try_from(everything.len()).unwrap(),
        "the snapshot holds what a reader saw before it was taken"
    );
    let mut follower = host.subscribe_from(offset).unwrap();
    assert_eq!(follower.offset(), offset);
    host.write(b"more\n").await.unwrap();

    everything.extend(read_until(&mut reference, END).await);
    // `read_until` fails on a chunk that does not start where the one before
    // ended, so a gap or a duplicate on either reader fails here.
    let followed = read_until(&mut follower, END).await;
    let offset = usize::try_from(offset).unwrap();
    assert!(
        offset < everything.len(),
        "the output went on after the snapshot"
    );
    assert_eq!(
        String::from_utf8_lossy(&followed),
        String::from_utf8_lossy(&everything[offset..]),
        "the output from the snapshot's offset is every later byte, once"
    );
    assert_eq!(
        host.output_position().total,
        u64::try_from(everything.len()).unwrap()
    );
    // The snapshot is a terminal of its own, holding the output before its
    // offset only: the second burst is not on it.
    let restored = snapshot.value.restore().unwrap();
    let text: String = restored
        .cells
        .iter()
        .flatten()
        .map(|cell| cell.text.as_str())
        .collect();
    assert!(!text.contains("line 02001"), "the snapshot: {text}");
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offset_older_than_the_replay_ring_is_refused_and_the_drop_is_reported() {
    let options = HostOptions {
        replay_bytes: 1024,
        ..HostOptions::default()
    };
    // Exact line endings, as in `TWO_BURSTS`.
    let script = "read go; stty -onlcr; i=0; \
                  while [ $i -lt 300 ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
                  printf 'end\\r\\n'; read rest";
    let host = TerminalHost::spawn(sh(script, SIZE), options)
        .await
        .unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    let everything = read_until(&mut output, END).await;

    let position = host.output_position();
    let total = u64::try_from(everything.len()).unwrap();
    assert_eq!(position.total, total);
    assert_eq!(position.first_retained, total - 1024);
    assert_eq!(position.dropped(), total - 1024);

    for offset in [0, position.first_retained - 1] {
        match host.subscribe_from(offset) {
            Err(TerminalError::Output(OutputError::Expired {
                offset: refused,
                first_retained,
            })) => {
                assert_eq!(refused, offset);
                assert_eq!(first_retained, position.first_retained);
            }
            other => panic!("offset {offset} older than the ring: {other:?}"),
        }
    }
    match host.subscribe_from(total + 1) {
        Err(TerminalError::Output(OutputError::Ahead {
            offset,
            total: read,
        })) => assert_eq!((offset, read), (total + 1, total)),
        other => panic!("an offset past the output: {other:?}"),
    }

    let mut retained = host.subscribe_from(position.first_retained).unwrap();
    let replayed = read_until(&mut retained, END).await;
    assert_eq!(replayed, everything[everything.len() - 1024..]);
    host.shutdown().await.unwrap();
}

/// How many lines the lagging reader test has the child print, one chunk
/// each, more than the live readers' channel holds.
const LAG_LINES: usize = OUTPUT_CHUNKS + 76;

/// Has a child print [`LAG_LINES`] lines, each only once the line before
/// was read, so each is a chunk of its own, while a second reader, which
/// subscribed first, reads nothing; returns that idle reader and all the
/// output.
async fn lag_a_reader(host: &TerminalHost) -> (Subscription, Vec<u8>) {
    let idle = host.subscribe().unwrap();
    let mut reader = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    let mut everything = read_until(&mut reader, b"ready\r\n").await;
    for line in 1..=LAG_LINES {
        host.write(b"\n").await.unwrap();
        everything.extend(read_until(&mut reader, format!("n{line}\r\n").as_bytes()).await);
    }
    assert_eq!(idle.offset(), 0);
    (idle, everything)
}

/// The child of [`lag_a_reader`]: without echo, it prints `ready`, then a
/// numbered line for each line it reads.
fn lagging_child() -> PtyCommand {
    sh(
        &format!(
            "read go; stty -echo; printf 'ready\\n'; i=0; \
             while [ $i -lt {LAG_LINES} ]; do read x; i=$((i+1)); printf 'n%d\\n' $i; done; \
             read rest"
        ),
        SIZE,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_that_fell_behind_catches_up_from_the_ring_or_is_told_it_lagged() {
    // Within the ring: the idle reader gets every byte once, in order.
    let host = spawn(lagging_child()).await;
    let (mut idle, everything) = lag_a_reader(&host).await;
    let caught_up = read_until(&mut idle, format!("n{LAG_LINES}\r\n").as_bytes()).await;
    assert_eq!(caught_up, everything);
    host.shutdown().await.unwrap();

    // Past the ring: the idle reader is told where it stopped, and nothing
    // after a hole is ever handed to it.
    let options = HostOptions {
        replay_bytes: 64,
        ..HostOptions::default()
    };
    let host = TerminalHost::spawn(lagging_child(), options).await.unwrap();
    let (mut idle, _) = lag_a_reader(&host).await;
    for _ in 0..2 {
        match idle.recv().await {
            Err(OutputError::Lagged { offset }) => assert_eq!(offset, 0),
            other => panic!("a reader behind the ring: {other:?}"),
        }
    }
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_child_reads_the_terminals_answers_to_its_cursor_position_queries_in_order() {
    // Without canonical mode and echo, `dd` takes the two answers as they
    // come, twelve bytes, and `tr` makes their escapes printable.
    let script = "read go; stty -icanon -echo min 1 time 0; \
                  printf '\\033[5;7H\\033[6n\\033[2;3H\\033[6n'; \
                  answer=$(dd bs=1 count=12 2>/dev/null | tr '\\033' E); \
                  printf '\\033[10;1Hanswer[%s]\\n' \"$answer\"; read rest";
    let host = spawn(sh(script, SIZE)).await;
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();

    read_until(&mut output, b"answer[E[5;7RE[2;3R]").await;
    host.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_has_only_the_environment_working_directory_and_descriptors_it_was_given() {
    let dir = fs::canonicalize(env!("CARGO_TARGET_TMPDIR")).unwrap();
    assert_ne!(
        dir,
        std::env::current_dir().unwrap().canonicalize().unwrap()
    );
    let given = |program: &str| {
        PtyCommand::new(program, SIZE)
            .env("NOETAXIS_TERMINAL_FIRST", "one")
            .env("NOETAXIS_TERMINAL_SECOND", "two words")
            .current_dir(&dir)
    };
    // The test process has variables of its own, which the child must not
    // see.
    assert!(std::env::var_os("PATH").is_some());
    // And a descriptor without `FD_CLOEXEC`, as one the daemon inherited
    // from whatever started it: `dup` does not set the flag. The child must
    // not keep it, which the comparison with the reference below checks.
    let null = fs::File::open("/dev/null").unwrap();
    let inherited = rustix::io::dup(&null).unwrap();
    let flags = rustix::io::fcntl_getfd(&inherited).unwrap();
    assert!(!flags.contains(rustix::io::FdFlags::CLOEXEC));

    // Each child prints and ends before its reader subscribes: the replay
    // ring holds its whole output, which ends once the child was reaped.
    let mut env = spawn(given("/usr/bin/env")).await;
    assert_eq!(exit(&mut env).await, Exit::Code(0));
    let printed = read_to_end(&mut env.subscribe_from(0).unwrap()).await;
    let printed = String::from_utf8(printed).unwrap();
    let variables: BTreeSet<&str> = printed
        .split("\r\n")
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        variables,
        BTreeSet::from([
            "NOETAXIS_TERMINAL_FIRST=one",
            "NOETAXIS_TERMINAL_SECOND=two words"
        ]),
        "the child's whole environment"
    );
    env.shutdown().await.unwrap();

    let mut pwd = spawn(given("/bin/pwd").args(["-P"])).await;
    assert_eq!(exit(&mut pwd).await, Exit::Code(0));
    let printed = read_to_end(&mut pwd.subscribe_from(0).unwrap()).await;
    assert_eq!(
        String::from_utf8(printed).unwrap(),
        format!("{}\r\n", dir.display())
    );
    pwd.shutdown().await.unwrap();

    // `ls` lists the descriptors it has: 0, 1 and 2, and those it opened
    // itself to list them, which it also has when the test runs it with
    // nothing but its standard streams.
    let mut ls = spawn(given("/bin/ls").args(["-1", "/dev/fd/"])).await;
    assert_eq!(exit(&mut ls).await, Exit::Code(0));
    let printed = read_to_end(&mut ls.subscribe_from(0).unwrap()).await;
    let on_the_pty = descriptor_list(&String::from_utf8(printed).unwrap(), "\r\n");
    // The reference runs outside the PTY spawn path, so it can inherit a
    // PTY another test of this binary is opening at that moment, before the
    // descriptor is marked close-on-exec. Its shell closes every descriptor
    // above 2 before it runs `ls`, so the reference has exactly the standard
    // streams however the tests are scheduled.
    let alone = std::process::Command::new("/bin/bash")
        .args([
            "-c",
            "for fd in /dev/fd/*; do n=${fd##*/}; \
             if [ \"$n\" -gt 2 ]; then eval \"exec $n>&-\"; fi; done; \
             exec /bin/ls -1 /dev/fd/",
        ])
        .env_clear()
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(alone.status.success());
    let alone = descriptor_list(&String::from_utf8(alone.stdout).unwrap(), "\n");
    assert!(alone.is_superset(&BTreeSet::from([0, 1, 2])), "{alone:?}");
    assert_eq!(on_the_pty, alone, "the child's descriptors");
    ls.shutdown().await.unwrap();
    // The spawn marked it `FD_CLOEXEC`, and left it open for its owner.
    let flags = rustix::io::fcntl_getfd(&inherited).unwrap();
    assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
}

/// The descriptor numbers `ls -1 /dev/fd/` printed, one per line.
fn descriptor_list(printed: &str, line_ending: &str) -> BTreeSet<u32> {
    printed
        .split(line_ending)
        .filter(|line| !line.is_empty())
        .map(|line| line.parse().unwrap())
        .collect()
}

/// Waits until the output holds `marker`, which the child prints last.
///
/// A reader that falls behind past a small replay ring is refused the bytes
/// it lost; the marker is among the last bytes, so it reads on from the
/// oldest retained byte.
async fn wait_for_last(host: &TerminalHost, marker: &[u8]) {
    let waiting = async {
        let mut output = host.subscribe().unwrap();
        let mut seen = Vec::new();
        loop {
            match output.recv().await {
                Ok(Some(chunk)) => {
                    let from = seen.len().saturating_sub(marker.len());
                    seen.extend_from_slice(&chunk.bytes);
                    if seen[from..]
                        .windows(marker.len())
                        .any(|window| window == marker)
                    {
                        return;
                    }
                }
                Ok(None) => panic!("the output ended before the marker"),
                Err(OutputError::Lagged { .. }) => {
                    output = host
                        .subscribe_from(host.output_position().first_retained)
                        .unwrap();
                    seen.clear();
                }
                Err(error) => panic!("the reader failed: {error}"),
            }
        }
    };
    if timeout(DEADLINE, waiting).await.is_err() {
        panic!("no marker in the output within {DEADLINE:?}");
    }
}

/// How many lines the scrollback test prints.
const SCROLLBACK_LINES: u32 = 20_000;

#[tokio::test(flavor = "multi_thread")]
async fn output_past_a_small_scrollback_cap_drops_the_oldest_history_and_reports_the_drop() {
    let options = HostOptions {
        scrollback_bytes: 64 * 1024,
        replay_bytes: 4096,
    };
    // Exact line endings, as in `TWO_BURSTS`.
    let script = format!(
        "read go; stty -onlcr; i=0; \
         while [ $i -lt {SCROLLBACK_LINES} ]; do i=$((i+1)); printf 'line %05d\\r\\n' $i; done; \
         printf 'end\\r\\n'; read rest"
    );
    let host = TerminalHost::spawn(sh(&script, SIZE), options)
        .await
        .unwrap();
    host.write(b"go\n").await.unwrap();
    wait_for_last(&host, END).await;

    let kept = host.scrollback(usize::MAX).await.unwrap();
    let rows = kept.value.rows;
    assert_eq!(kept.value.text.len(), rows);
    assert_eq!(kept.offset, host.output_position().total);
    assert!(rows > 0, "the newest history is kept");
    assert!(
        rows < usize::try_from(SCROLLBACK_LINES).unwrap() / 2,
        "the oldest history is dropped: {rows} rows kept"
    );
    // The history is the newest lines, in order, right above the screen.
    let screen = host.screen().await.unwrap().value;
    let top: String = screen.cells[0]
        .iter()
        .map(|cell| cell.text.as_str())
        .collect();
    let first_on_screen: u32 = top.trim_start_matches("line ").trim().parse().unwrap();
    let oldest_kept = first_on_screen - u32::try_from(rows).unwrap();
    assert!(oldest_kept > 1, "line 00001 is gone");
    let expected: Vec<String> = (oldest_kept..first_on_screen)
        .map(|line| format!("line {line:05}"))
        .collect();
    assert_eq!(kept.value.text, expected);
    assert_eq!(host.scrollback_rows().await.unwrap().value, rows);

    // A bounded read is the newest rows of the same history.
    let newest = host.scrollback(5).await.unwrap().value;
    assert_eq!(newest.rows, rows);
    assert_eq!(newest.text, expected[expected.len() - 5..]);

    // The replay ring dropped all but its last 4096 bytes, and says so.
    let position = host.output_position();
    assert_eq!(position.dropped(), position.total - 4096);
    host.shutdown().await.unwrap();
}

#[test]
fn the_linked_libghostty_vt_reports_its_version() {
    assert_eq!(emulator_version().unwrap(), "1.0.1");
}
