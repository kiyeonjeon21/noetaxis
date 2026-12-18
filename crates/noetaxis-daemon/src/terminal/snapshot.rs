//! Snapshots of a terminal, and the screen a terminal shows.
//!
//! A [`Snapshot`] is libghostty-vt's own snapshot of a terminal: the
//! binding's `snapshot::encode`, whose documentation describes "an ordered,
//! CRC-protected binary record stream that holds everything needed to render
//! and resume a terminal, including any unfinished VT parser input, followed
//! by older scrollback pages".
//! It holds both screens, the cursor, the modes and styles, and the
//! scrollback.
//! [`Snapshot::restore`] rebuilds a new libghostty-vt terminal from the bytes
//! alone, with the binding's `snapshot::Decoder`, and reads its [`Screen`].
//!
//! # Stability
//!
//! The format belongs to the linked libghostty-vt release (vt-1.0.1, through
//! ghostty-vt 0.9.0, pinned exactly in the workspace manifest).
//! Nothing here promises that another release decodes these bytes, so a
//! snapshot is for the daemon that took it, not a file format to keep across
//! an upgrade of the emulator.
//!
//! # Screen
//!
//! [`Screen`] is a plain value of what a terminal shows, read through the
//! binding's safe API: its size, whether the alternate screen is active, the
//! cursor, and the text and style of every cell of the active area.
//! Two screens are equal when a person would see the same terminal, so a
//! restored terminal is compared with the live one, or with a screen written
//! by hand, with `==`.
//!
//! # Scrollback
//!
//! [`Scrollback`] is how many rows of history the active screen keeps above
//! its active area, and the text of the newest of them, as many as the
//! caller asked for: the cells of each row read through the binding's
//! history points (`Point::History`, row 0 the oldest), the spacer cells of
//! wide characters skipped, a cell with no text read as a space and the
//! spaces at the end of a row removed.
//! It holds no style: the history is for reading back, the screen for
//! drawing.
//!
//! Decoding is CPU work on the calling thread: a caller on a runtime worker
//! restores a large snapshot with `spawn_blocking`.

use ghostty_vt::Terminal;
use ghostty_vt::screen::{CellWide, GridRef, Screen as ActiveScreen};
use ghostty_vt::snapshot::{Decoder, encode};
use ghostty_vt::style::{Style, StyleColor, Underline};
use ghostty_vt::terminal::{Point, PointCoordinate};

/// How many code points a cell's grapheme cluster is first read into; a
/// longer cluster is read again with the size libghostty-vt asks for.
const GRAPHEME_CODE_POINTS: usize = 8;

/// Everything that can go wrong with a snapshot or a screen.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// libghostty-vt could not encode the terminal.
    #[error("cannot encode a snapshot of the terminal: {0}")]
    Encode(#[source] ghostty_vt::Error),

    /// libghostty-vt could not decode the bytes, which are not a complete
    /// snapshot of this release.
    #[error("cannot decode the snapshot: {0}")]
    Decode(#[source] ghostty_vt::Error),

    /// libghostty-vt could not report part of what the terminal shows.
    #[error("cannot read the terminal's {what}: {source}")]
    Read {
        /// What was being read.
        what: &'static str,
        /// The underlying cause.
        #[source]
        source: ghostty_vt::Error,
    },
}

/// The encoded snapshot of a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    bytes: Vec<u8>,
}

impl Snapshot {
    /// Encodes `terminal`.
    pub(crate) fn encode(terminal: &Terminal) -> Result<Self, SnapshotError> {
        let bytes = encode(terminal).map_err(SnapshotError::Encode)?;
        Ok(Self {
            bytes: bytes.to_vec(),
        })
    }

    /// A snapshot of bytes an earlier [`Snapshot::into_bytes`] returned.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// The encoded snapshot.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Decodes the bytes into a new libghostty-vt terminal and returns what
    /// it shows.
    pub fn restore(&self) -> Result<Screen, SnapshotError> {
        Screen::read(&self.decode()?)
    }

    /// Decodes the bytes into a new libghostty-vt terminal and returns what
    /// it shows and its scrollback, with the text of the newest `max_rows`
    /// rows of its history.
    pub fn restore_with_scrollback(
        &self,
        max_rows: usize,
    ) -> Result<(Screen, Scrollback), SnapshotError> {
        let terminal = self.decode()?;
        Ok((
            Screen::read(&terminal)?,
            Scrollback::read(&terminal, max_rows)?,
        ))
    }

    /// A new libghostty-vt terminal decoded from the bytes.
    fn decode(&self) -> Result<Terminal, SnapshotError> {
        Decoder::new(self.bytes.as_slice())
            .and_then(Decoder::decode)
            .map_err(SnapshotError::Decode)
    }
}

/// What a terminal shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    /// Rows.
    pub rows: u16,
    /// Columns.
    pub cols: u16,
    /// Whether the alternate screen is active.
    pub alternate: bool,
    /// Where the cursor is.
    pub cursor: Cursor,
    /// Every cell of the active area, row by row from the top, each row from
    /// the left.
    pub cells: Vec<Vec<Cell>>,
}

/// A cursor position, from zero at the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// The row.
    pub row: u16,
    /// The column.
    pub col: u16,
}

/// One cell of a screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cell {
    /// The cell's grapheme cluster, empty for a cell with no text.
    pub text: String,
    /// The cell's style.
    pub style: CellStyle,
}

/// The style of a cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CellStyle {
    /// The foreground color.
    pub fg: Color,
    /// The background color.
    pub bg: Color,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Faint.
    pub faint: bool,
    /// Foreground and background swapped.
    pub inverse: bool,
    /// Underlined, in any underline style.
    pub underline: bool,
    /// Struck through.
    pub strikethrough: bool,
}

/// A color of a cell's style.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Color {
    /// The terminal's default color.
    #[default]
    Default,
    /// An entry of the 256-color palette.
    Palette(u8),
    /// A direct color.
    Rgb(u8, u8, u8),
}

impl From<StyleColor> for Color {
    fn from(color: StyleColor) -> Self {
        match color {
            StyleColor::None => Self::Default,
            StyleColor::Palette(index) => Self::Palette(index.0),
            StyleColor::Rgb(rgb) => Self::Rgb(rgb.r, rgb.g, rgb.b),
        }
    }
}

impl From<Style> for CellStyle {
    fn from(style: Style) -> Self {
        Self {
            fg: style.fg_color.into(),
            bg: style.bg_color.into(),
            bold: style.bold,
            italic: style.italic,
            faint: style.faint,
            inverse: style.inverse,
            underline: style.underline != Underline::None,
            strikethrough: style.strikethrough,
        }
    }
}

impl Screen {
    /// Reads what `terminal` shows.
    pub(crate) fn read(terminal: &Terminal) -> Result<Self, SnapshotError> {
        let read = |what| move |source| SnapshotError::Read { what, source };
        let rows = terminal.rows().map_err(read("rows"))?;
        let cols = terminal.cols().map_err(read("columns"))?;
        let alternate =
            terminal.active_screen().map_err(read("active screen"))? == ActiveScreen::Alternate;
        let cursor = Cursor {
            row: terminal.cursor_y().map_err(read("cursor row"))?,
            col: terminal.cursor_x().map_err(read("cursor column"))?,
        };
        let mut cells = Vec::with_capacity(usize::from(rows));
        for y in 0..rows {
            let mut row = Vec::with_capacity(usize::from(cols));
            for x in 0..cols {
                row.push(read_cell(terminal, x, y)?);
            }
            cells.push(row);
        }
        Ok(Self {
            rows,
            cols,
            alternate,
            cursor,
            cells,
        })
    }
}

/// The scrollback of a terminal: how many rows it keeps, and the text of the
/// newest of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scrollback {
    /// How many rows of history the active screen keeps.
    pub rows: usize,
    /// The text of the newest rows, at most as many as asked for, the
    /// oldest of them first, each without its trailing spaces.
    pub text: Vec<String>,
}

impl Scrollback {
    /// Reads how many history rows `terminal` keeps and the text of the
    /// newest `max_rows` of them.
    pub(crate) fn read(terminal: &Terminal, max_rows: usize) -> Result<Self, SnapshotError> {
        let read = |what| move |source| SnapshotError::Read { what, source };
        let rows = terminal
            .scrollback_rows()
            .map_err(read("scrollback rows"))?;
        let cols = terminal.cols().map_err(read("columns"))?;
        let mut text = Vec::with_capacity(rows.min(max_rows));
        for y in rows.saturating_sub(max_rows)..rows {
            let y = u32::try_from(y).map_err(|_| SnapshotError::Read {
                what: "scrollback row",
                source: ghostty_vt::Error::InvalidValue,
            })?;
            text.push(read_history_row(terminal, y, cols)?);
        }
        Ok(Self { rows, text })
    }
}

/// Reads the text of row `y` of the history.
fn read_history_row(terminal: &Terminal, y: u32, cols: u16) -> Result<String, SnapshotError> {
    let read = |what| move |source| SnapshotError::Read { what, source };
    let mut row = String::new();
    for x in 0..cols {
        let grid = terminal
            .grid_ref(Point::History(PointCoordinate { x, y }))
            .map_err(read("scrollback cell"))?;
        let wide = grid
            .cell()
            .and_then(|cell| cell.wide())
            .map_err(read("scrollback cell width"))?;
        if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
            continue;
        }
        let text = read_text(&grid).map_err(read("scrollback cell text"))?;
        if text.is_empty() {
            row.push(' ');
        } else {
            row.push_str(&text);
        }
    }
    row.truncate(row.trim_end_matches(' ').len());
    Ok(row)
}

/// Reads the cell at column `x` and row `y` of the active area.
fn read_cell(terminal: &Terminal, x: u16, y: u16) -> Result<Cell, SnapshotError> {
    let read = |what| move |source| SnapshotError::Read { what, source };
    let point = Point::Active(PointCoordinate { x, y: u32::from(y) });
    let grid = terminal.grid_ref(point).map_err(read("cell"))?;
    let text = read_text(&grid).map_err(read("cell text"))?;
    let style = grid.style().map_err(read("cell style"))?;
    Ok(Cell {
        text,
        style: style.into(),
    })
}

/// Reads a cell's grapheme cluster.
fn read_text(grid: &GridRef<'_>) -> Result<String, ghostty_vt::Error> {
    let mut code_points = vec!['\0'; GRAPHEME_CODE_POINTS];
    let len = match grid.graphemes(&mut code_points) {
        Err(ghostty_vt::Error::OutOfSpace { required }) => {
            code_points.resize(required, '\0');
            grid.graphemes(&mut code_points)
        }
        read_once => read_once,
    }?;
    Ok(code_points.into_iter().take(len).collect())
}
