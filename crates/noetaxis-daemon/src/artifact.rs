//! The files of result artifacts: where they live, how a result is written
//! into one, how it is read back by pages and how the directory is kept
//! free of files no record points at.
//!
//! Everything here is synchronous file work and runs on blocking threads
//! only; the store records an artifact, this module never touches the
//! store.
//!
//! # Layout
//!
//! Artifacts live in the [`ARTIFACTS_DIR`] directory of the state directory,
//! created with mode 0700 by [`ArtifactDir::open`].
//! A query has at most one artifact, `<QUERY_ID>.arrow`, so the file name
//! is known before any artifact ID is minted; the store keeps the path
//! relative to the state directory, `artifacts/<QUERY_ID>.arrow`
//! ([`ArtifactDir::relative_path`]), so a state directory can move.
//!
//! # Writing
//!
//! [`ArtifactWriter`] writes the Arrow IPC file format into
//! `<QUERY_ID>.arrow.tmp`, created with mode 0600, one record batch at a
//! time, and keeps the row count of every batch it wrote.
//! It enforces two caps, [`Caps`]:
//!
//! - the row cap: a batch that would pass it is cut to the rows that fit;
//! - the byte cap: the finished file, footer included, is never larger.
//!   Before a batch is written its encoded size is measured with a fresh
//!   [`StreamEncoder`], which emits the batch's dictionaries as well, so the
//!   measure is at least what the file writer adds for it; with the bytes
//!   written so far and a bound on the footer, a batch that would pass the
//!   cap is cut to its longest prefix that fits, found by bisection.
//!
//! Either cut sets `truncated` and stops the writer: a later batch is not
//! written.
//! A result whose rows end exactly at the row cap is not truncated; only a
//! row that was left out makes it so.
//! Batches without rows are not written.
//!
//! [`ArtifactWriter::finish`] writes the footer, syncs the file, renames it
//! to `<QUERY_ID>.arrow` and syncs the directory, so a recorded artifact
//! always names a complete, durable file.
//! [`ArtifactWriter::abort`], and dropping an unfinished writer, remove the
//! temporary file.
//!
//! # Reading
//!
//! [`read_page`] opens a finished file, reads its footer (and its
//! dictionaries), seeks to the first batch that overlaps the requested rows
//! by its index in the footer, reads only the batches that overlap, slices
//! the first and the last, and returns an Arrow IPC stream: the schema
//! first, then the rows, then the end-of-stream marker.
//! A range past the end gives a stream with the schema only.
//! A page holds at most [`MAX_PAGE_ROWS`] rows.
//!
//! # Cleanup
//!
//! [`ArtifactDir::sweep`] runs when the daemon starts: it removes every
//! entry of the directory that is not a recorded artifact file, temporary
//! files and finished files whose record never committed alike, and reports
//! a recorded file that is missing or whose footer does not read.
//!
//! # What the Arrow IPC crate was verified to do
//!
//! Read in the source of `arrow-ipc` 60.2.0 (in the Cargo registry,
//! `arrow-ipc-60.2.0/src/`), and exercised by `tests/artifact_files.rs`:
//!
//! - `writer.rs`, `FileWriter::try_new_with_options`: writes the magic and
//!   the schema message at creation, and tracks dictionaries with
//!   `DictionaryTracker::new(true)`, so a dictionary that changes between
//!   batches is refused, as the IPC file format allows one dictionary per
//!   field.
//! - `writer.rs`, `FileWriter::write`: writes the batch's new dictionaries
//!   and the record batch message, and records a footer block for each.
//! - `writer.rs`, `FileWriter::finish`: writes the end-of-stream marker, the
//!   footer flatbuffer (schema, dictionary blocks, record batch blocks), its
//!   length and the closing magic, then flushes the writer; it does not sync.
//! - `writer.rs`, `StreamEncoder::encode`: on its first call encodes the
//!   schema message, then the batch's dictionaries and record batch, with
//!   the same default options as `FileWriter`.
//! - `reader.rs`, `FileReaderBuilder::build`: reads the last ten bytes, the
//!   footer and every dictionary block, and no record batch.
//! - `reader.rs`, `FileReader::set_index` and `maybe_next`: set the current
//!   block and read only that block, so a page reads no batch before it.
//! - `convert.rs`, `IpcSchemaEncoder::schema_to_fb_offset` and `build_field`
//!   on the way out, `try_fb_to_schema` and the conversion of each IPC field
//!   on the way in: schema and field custom metadata are written to and read
//!   from the IPC schema, so `noetaxis.postgres.type` survives a round trip,
//!   as do dictionary and nested types (`tests/artifact_files.rs`).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use arrow_ipc::reader::FileReader;
use arrow_ipc::writer::{
    DictionaryTracker, FileWriter, IpcDataGenerator, IpcWriteOptions, StreamEncoder, StreamWriter,
    write_message,
};
use noetaxis_core::{ArrowError, RecordBatch, Schema, SchemaRef};

use crate::state_dir::{self, FILE_MODE, StateDirError};

/// The directory of the artifact files in the state directory.
pub const ARTIFACTS_DIR: &str = "artifacts";

/// The extension of a finished artifact file.
pub const FILE_EXTENSION: &str = ".arrow";

/// The extension of an artifact file being written.
pub const TEMP_EXTENSION: &str = ".arrow.tmp";

/// The content type of an artifact file, the Arrow IPC file format.
pub const FILE_CONTENT_TYPE: &str = "application/vnd.apache.arrow.file";

/// The content type of a page, the Arrow IPC stream format.
pub const PAGE_CONTENT_TYPE: &str = "application/vnd.apache.arrow.stream";

/// The most rows one page holds; a larger limit is lowered to it.
pub const MAX_PAGE_ROWS: u64 = 100_000;

/// The environment variable of the per-artifact row cap.
pub const MAX_ROWS_VAR: &str = "NOETAXIS_ARTIFACT_MAX_ROWS";

/// The environment variable of the per-artifact byte cap.
pub const MAX_BYTES_VAR: &str = "NOETAXIS_ARTIFACT_MAX_BYTES";

/// The environment variable of the per-workspace artifact quota.
pub const WORKSPACE_QUOTA_VAR: &str = "NOETAXIS_WORKSPACE_QUOTA_BYTES";

/// The default per-artifact row cap: ten million rows.
pub const DEFAULT_MAX_ROWS: u64 = 10_000_000;

/// The default per-artifact byte cap: 1 GiB.
pub const DEFAULT_MAX_BYTES: u64 = 1 << 30;

/// The default per-workspace quota of artifact bytes: 10 GiB.
pub const DEFAULT_WORKSPACE_QUOTA_BYTES: u64 = 10 << 30;

/// The size of one block, the location of a message, in the footer.
const FOOTER_BLOCK_LEN: u64 = 24;

/// Room for the alignment padding of the footer's vectors and tables.
const FOOTER_SLACK: u64 = 64;

/// The most bisection steps to find the prefix of a batch that fits the
/// byte cap; enough for any batch of up to 2^32 rows.
const MAX_BISECTIONS: u32 = 32;

/// The caps of one artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// The most rows the artifact holds.
    pub max_rows: u64,
    /// The most bytes the finished file holds, footer included.
    pub max_bytes: u64,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_ROWS,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

/// Everything that can go wrong with an artifact file.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    /// The artifact directory could not be created.
    #[error(transparent)]
    StateDir(#[from] StateDirError),

    /// A file or the directory could not be created, written, synced,
    /// renamed, read or removed.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file or directory at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },

    /// The Arrow IPC writer or reader failed.
    #[error("cannot {action} {}: {source}", path.display())]
    Arrow {
        /// What was being done.
        action: &'static str,
        /// The file at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: ArrowError,
    },

    /// A query ID that is not a plain file name, or a relative path that
    /// does not name a finished artifact file of the directory.
    #[error("{0:?} does not name an artifact file")]
    InvalidName(String),

    /// The byte cap is smaller than a file without rows of this schema.
    #[error("the artifact byte cap of {cap} bytes is below the {needed} bytes of an empty result")]
    ByteCapTooSmall {
        /// The byte cap.
        cap: u64,
        /// The size of a finished file without rows, with its footer bound.
        needed: u64,
    },

    /// A file whose batches do not match the row counts recorded for it.
    #[error("the artifact file {} does not match its record: {reason}", path.display())]
    Mismatch {
        /// The file at fault.
        path: PathBuf,
        /// What does not match.
        reason: String,
    },
}

/// The artifact directory of a state directory.
#[derive(Debug, Clone)]
pub struct ArtifactDir {
    state_dir: PathBuf,
    dir: PathBuf,
}

impl ArtifactDir {
    /// The artifact directory of the existing state directory `state_dir`,
    /// created with mode 0700 when it does not exist.
    pub fn open(state_dir: &Path) -> Result<Self, ArtifactError> {
        let dir = state_dir.join(ARTIFACTS_DIR);
        state_dir::create_private_dir(&dir)?;
        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            dir,
        })
    }

    /// The directory itself.
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// The path the store records for the artifact of `query_id`, relative
    /// to the state directory: `artifacts/<QUERY_ID>.arrow`.
    pub fn relative_path(query_id: &str) -> Result<String, ArtifactError> {
        check_stem(query_id)?;
        Ok(format!("{ARTIFACTS_DIR}/{query_id}{FILE_EXTENSION}"))
    }

    /// The finished file of the artifact of `query_id`.
    pub fn final_path(&self, query_id: &str) -> Result<PathBuf, ArtifactError> {
        check_stem(query_id)?;
        Ok(self.dir.join(format!("{query_id}{FILE_EXTENSION}")))
    }

    /// The temporary file the artifact of `query_id` is written to.
    pub fn temp_path(&self, query_id: &str) -> Result<PathBuf, ArtifactError> {
        check_stem(query_id)?;
        Ok(self.dir.join(format!("{query_id}{TEMP_EXTENSION}")))
    }

    /// The file a recorded relative path names, which must be a finished
    /// artifact file directly in this directory.
    pub fn resolve(&self, relative_path: &str) -> Result<PathBuf, ArtifactError> {
        let invalid = || ArtifactError::InvalidName(relative_path.to_owned());
        let name = relative_path
            .strip_prefix(ARTIFACTS_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or_else(invalid)?;
        let stem = name.strip_suffix(FILE_EXTENSION).ok_or_else(invalid)?;
        check_stem(stem).map_err(|_| invalid())?;
        Ok(self.state_dir.join(relative_path))
    }

    /// Starts writing the artifact of `query_id`, whose batches have
    /// `schema`, within `caps`.
    pub fn create(
        &self,
        query_id: &str,
        schema: &Schema,
        caps: Caps,
    ) -> Result<ArtifactWriter, ArtifactError> {
        ArtifactWriter::create(self, query_id, schema, caps)
    }

    /// A page of the recorded artifact at `relative_path`; see
    /// [`read_page`].
    pub fn read_page(
        &self,
        relative_path: &str,
        batch_rows: &[u64],
        offset: u64,
        limit: u64,
    ) -> Result<Vec<u8>, ArtifactError> {
        read_page(&self.resolve(relative_path)?, batch_rows, offset, limit)
    }

    /// Removes every entry of the directory but the recorded artifact files
    /// `recorded`, relative paths as the store keeps them, and reports a
    /// recorded file that is missing or whose footer does not read.
    ///
    /// It runs when the daemon starts, before any query, so no artifact is
    /// being written.
    pub fn sweep<'a>(
        &self,
        recorded: impl IntoIterator<Item = &'a str>,
    ) -> Result<SweepReport, ArtifactError> {
        let mut report = SweepReport::default();
        let mut kept = HashSet::new();
        for relative_path in recorded {
            let Ok(path) = self.resolve(relative_path) else {
                report.missing.push(relative_path.to_owned());
                continue;
            };
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    if check(&path).is_err() {
                        report.unreadable.push(relative_path.to_owned());
                    }
                }
                Ok(_) => report.unreadable.push(relative_path.to_owned()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    report.missing.push(relative_path.to_owned());
                }
                Err(source) => return Err(io_error("read the metadata of", &path, source)),
            }
            if let Some(name) = path.file_name() {
                kept.insert(name.to_owned());
            }
        }
        let entries =
            fs::read_dir(&self.dir).map_err(|source| io_error("read", &self.dir, source))?;
        for entry in entries {
            let entry = entry.map_err(|source| io_error("read", &self.dir, source))?;
            let name = entry.file_name();
            if kept.contains(&name) {
                continue;
            }
            let path = entry.path();
            let is_dir = entry
                .file_type()
                .map_err(|source| io_error("read the type of", &path, source))?
                .is_dir();
            let removed = if is_dir {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            match removed {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(source) => return Err(io_error("remove", &path, source)),
            }
            report.removed.push(name.to_string_lossy().into_owned());
        }
        if !report.removed.is_empty() {
            sync_dir(&self.dir)?;
        }
        report.removed.sort();
        Ok(report)
    }

    /// Removes the recorded artifact file at `relative_path`; a file that is
    /// already gone is not an error.
    pub fn remove(&self, relative_path: &str) -> Result<(), ArtifactError> {
        let path = self.resolve(relative_path)?;
        match fs::remove_file(&path) {
            Ok(()) => sync_dir(&self.dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(io_error("remove", &path, source)),
        }
    }
}

/// What [`ArtifactDir::sweep`] did and found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// The names of the entries it removed, in order.
    pub removed: Vec<String>,
    /// The recorded relative paths whose file does not exist, or that name
    /// no artifact file.
    pub missing: Vec<String>,
    /// The recorded relative paths whose file is not a file or whose footer
    /// does not read.
    pub unreadable: Vec<String>,
}

/// A finished artifact file, as [`ArtifactWriter::finish`] leaves it.
#[derive(Debug, Clone)]
pub struct FinishedArtifact {
    /// The path relative to the state directory, as the store records it.
    pub relative_path: String,
    /// The size of the file in bytes, read from its metadata.
    pub byte_size: u64,
    /// The rows in the file.
    pub row_count: u64,
    /// The rows of each record batch in the file, in order.
    pub batch_rows: Vec<u64>,
    /// Whether a cap left rows of the result out.
    pub truncated: bool,
    /// The schema of the file.
    pub schema: SchemaRef,
}

/// A writer that counts the bytes it passes on.
struct Counting<W> {
    inner: W,
    count: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.count += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Writes one artifact file; see the [module documentation](self).
pub struct ArtifactWriter {
    dir: PathBuf,
    temp: PathBuf,
    final_path: PathBuf,
    relative_path: String,
    /// The IPC writer, until the file is finished or abandoned.
    writer: Option<FileWriter<Counting<BufWriter<File>>>>,
    /// Whether the temporary file may exist: from its creation until it is
    /// renamed or removed.
    pending: bool,
    schema: SchemaRef,
    caps: Caps,
    rows: u64,
    batch_rows: Vec<u64>,
    truncated: bool,
    /// Whether the writer takes no more rows.
    stopped: bool,
    /// The bytes of the schema message a fresh stream encoder starts with.
    schema_message_len: u64,
    /// What finishing a file without batches adds: the end-of-stream
    /// marker, the footer, its length and the closing magic.
    footer_base: u64,
    /// The dictionaries of the schema, each written once, with the first
    /// batch.
    dictionaries: u64,
    /// The footer blocks of what was written so far.
    blocks: u64,
}

impl std::fmt::Debug for ArtifactWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactWriter")
            .field("temp", &self.temp)
            .field("caps", &self.caps)
            .field("rows", &self.rows)
            .field("truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

impl ArtifactWriter {
    fn create(
        dir: &ArtifactDir,
        query_id: &str,
        schema: &Schema,
        caps: Caps,
    ) -> Result<Self, ArtifactError> {
        let temp = dir.temp_path(query_id)?;
        let final_path = dir.final_path(query_id)?;
        let relative_path = ArtifactDir::relative_path(query_id)?;
        let arrow = |action, source| ArtifactError::Arrow {
            action,
            path: temp.clone(),
            source,
        };
        let options = IpcWriteOptions::default();

        let schema_message_len = {
            let mut tracker = DictionaryTracker::new(false);
            let encoded = IpcDataGenerator::default().schema_to_bytes_with_dictionary_tracker(
                schema,
                &mut tracker,
                &options,
            );
            let (meta, body) = write_message(io::sink(), encoded, &options)
                .map_err(|source| arrow("measure the schema of", source))?;
            (meta + body) as u64
        };
        let dictionaries = {
            let mut tracker = DictionaryTracker::new(true);
            IpcDataGenerator::default().schema_to_bytes_with_dictionary_tracker(
                schema,
                &mut tracker,
                &options,
            );
            tracker.dict_id().len() as u64
        };
        let footer_base = {
            let mut empty = FileWriter::try_new(
                Counting {
                    inner: io::sink(),
                    count: 0,
                },
                schema,
            )
            .map_err(|source| arrow("measure the footer of", source))?;
            let header = empty.get_ref().count;
            empty
                .finish()
                .map_err(|source| arrow("measure the footer of", source))?;
            empty.get_ref().count.saturating_sub(header)
        };

        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(FILE_MODE)
            .open(&temp)
            .map_err(|source| io_error("create", &temp, source))?;
        let mut writer = Self {
            dir: dir.dir.clone(),
            temp: temp.clone(),
            final_path,
            relative_path,
            writer: None,
            pending: true,
            schema: SchemaRef::new(schema.clone()),
            caps,
            rows: 0,
            batch_rows: Vec::new(),
            truncated: false,
            stopped: false,
            schema_message_len,
            footer_base,
            dictionaries,
            blocks: 0,
        };
        state_dir::restrict(&temp)?;
        let file_writer = FileWriter::try_new(
            Counting {
                inner: BufWriter::new(file),
                count: 0,
            },
            schema,
        )
        .map_err(|source| arrow("write the schema to", source))?;
        writer.writer = Some(file_writer);
        let needed = writer.projected(0, 0);
        if needed > caps.max_bytes {
            return Err(ArtifactError::ByteCapTooSmall {
                cap: caps.max_bytes,
                needed,
            });
        }
        Ok(writer)
    }

    /// Writes `batch`, within the caps.
    ///
    /// Answers whether the writer takes more rows: `false` once a cap cut
    /// the result, after which nothing more is written and the caller should
    /// stop reading the result.
    pub fn write(&mut self, batch: &RecordBatch) -> Result<bool, ArtifactError> {
        if self.stopped {
            if batch.num_rows() > 0 {
                self.truncated = true;
            }
            return Ok(false);
        }
        if batch.num_rows() == 0 {
            return Ok(true);
        }
        let room = self.caps.max_rows.saturating_sub(self.rows);
        if room == 0 {
            return Ok(self.stop());
        }
        let rows = batch.num_rows() as u64;
        let (batch, cut) = if rows > room {
            (batch.slice(0, to_usize(room)), true)
        } else {
            (batch.clone(), false)
        };
        if self.fits(&batch)? {
            self.commit(&batch)?;
            return Ok(if cut { self.stop() } else { true });
        }
        let fitting = self.longest_fitting_prefix(&batch)?;
        if fitting > 0 {
            self.commit(&batch.slice(0, fitting))?;
        }
        Ok(self.stop())
    }

    /// The rows written so far.
    pub fn row_count(&self) -> u64 {
        self.rows
    }

    /// Whether a cap left rows out so far.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Writes the footer, syncs the file, renames it to its final name and
    /// syncs the directory.
    pub fn finish(mut self) -> Result<FinishedArtifact, ArtifactError> {
        let Some(mut writer) = self.writer.take() else {
            return Err(io_error(
                "finish",
                &self.temp,
                io::Error::other("the writer is already finished"),
            ));
        };
        let arrow = |action, source| ArtifactError::Arrow {
            action,
            path: self.temp.clone(),
            source,
        };
        writer
            .finish()
            .map_err(|source| arrow("write the footer of", source))?;
        let counting = writer
            .into_inner()
            .map_err(|source| arrow("finish", source))?;
        let file = counting
            .inner
            .into_inner()
            .map_err(|error| io_error("write", &self.temp, error.into_error()))?;
        file.sync_all()
            .map_err(|source| io_error("sync", &self.temp, source))?;
        drop(file);
        fs::rename(&self.temp, &self.final_path)
            .map_err(|source| io_error("rename", &self.temp, source))?;
        self.pending = false;
        if let Err(error) = sync_dir(&self.dir) {
            // The file would never be recorded: leave nothing behind.
            let _ = fs::remove_file(&self.final_path);
            return Err(error);
        }
        let byte_size = fs::metadata(&self.final_path)
            .map_err(|source| io_error("read the metadata of", &self.final_path, source))?
            .len();
        Ok(FinishedArtifact {
            relative_path: std::mem::take(&mut self.relative_path),
            byte_size,
            row_count: self.rows,
            batch_rows: std::mem::take(&mut self.batch_rows),
            truncated: self.truncated,
            schema: self.schema.clone(),
        })
    }

    /// Abandons the file and removes it.
    pub fn abort(mut self) -> Result<(), ArtifactError> {
        self.writer = None;
        self.pending = false;
        match fs::remove_file(&self.temp) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(io_error("remove", &self.temp, source)),
        }
    }

    fn stop(&mut self) -> bool {
        self.truncated = true;
        self.stopped = true;
        false
    }

    /// The bound on the finished file's size with `extra` more bytes of
    /// messages and `blocks` more footer blocks.
    fn projected(&self, extra: u64, blocks: u64) -> u64 {
        let written = self
            .writer
            .as_ref()
            .map_or(0, |writer| writer.get_ref().count);
        written
            .saturating_add(extra)
            .saturating_add(self.footer_base)
            .saturating_add(FOOTER_BLOCK_LEN.saturating_mul(self.blocks + blocks))
            .saturating_add(FOOTER_SLACK)
    }

    /// The footer blocks writing one more batch adds at most: its record
    /// batch, and the dictionaries with the first batch.
    fn new_blocks(&self) -> u64 {
        if self.batch_rows.is_empty() {
            1 + self.dictionaries
        } else {
            1
        }
    }

    /// Whether writing `batch` keeps the finished file within the byte cap.
    fn fits(&self, batch: &RecordBatch) -> Result<bool, ArtifactError> {
        let mut encoder =
            StreamEncoder::try_new(&self.schema).map_err(|source| ArtifactError::Arrow {
                action: "measure a batch of",
                path: self.temp.clone(),
                source,
            })?;
        let encoded: u64 = encoder
            .encode(batch)
            .map_err(|source| ArtifactError::Arrow {
                action: "measure a batch of",
                path: self.temp.clone(),
                source,
            })?
            .iter()
            .map(|buffer| buffer.len() as u64)
            .sum();
        let message = encoded.saturating_sub(self.schema_message_len);
        Ok(self.projected(message, self.new_blocks()) <= self.caps.max_bytes)
    }

    /// The most leading rows of `batch` that fit the byte cap, found by
    /// bisection; `batch` itself does not fit.
    fn longest_fitting_prefix(&self, batch: &RecordBatch) -> Result<usize, ArtifactError> {
        let (mut fits, mut does_not) = (0, batch.num_rows());
        for _ in 0..MAX_BISECTIONS {
            if does_not - fits <= 1 {
                break;
            }
            let middle = fits + (does_not - fits) / 2;
            if self.fits(&batch.slice(0, middle))? {
                fits = middle;
            } else {
                does_not = middle;
            }
        }
        Ok(fits)
    }

    fn commit(&mut self, batch: &RecordBatch) -> Result<(), ArtifactError> {
        let blocks = self.new_blocks();
        let Some(writer) = self.writer.as_mut() else {
            return Err(io_error(
                "write",
                &self.temp,
                io::Error::other("the writer is already finished"),
            ));
        };
        writer.write(batch).map_err(|source| ArtifactError::Arrow {
            action: "write a batch to",
            path: self.temp.clone(),
            source,
        })?;
        let rows = batch.num_rows() as u64;
        self.rows += rows;
        self.batch_rows.push(rows);
        self.blocks += blocks;
        Ok(())
    }
}

impl Drop for ArtifactWriter {
    fn drop(&mut self) {
        self.writer = None;
        if self.pending {
            // An unfinished file is never recorded; a failure to remove it
            // leaves a file the next sweep removes.
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// The rows `offset..offset + limit` of the finished artifact file at
/// `path`, whose batches hold `batch_rows` rows, as an Arrow IPC stream with
/// the schema first.
///
/// `limit` is lowered to [`MAX_PAGE_ROWS`]; a range past the end gives the
/// schema alone.
/// Only the footer, the dictionaries and the batches that overlap the range
/// are read.
pub fn read_page(
    path: &Path,
    batch_rows: &[u64],
    offset: u64,
    limit: u64,
) -> Result<Vec<u8>, ArtifactError> {
    let arrow = |action, source| ArtifactError::Arrow {
        action,
        path: path.to_path_buf(),
        source,
    };
    let mismatch = |reason: String| ArtifactError::Mismatch {
        path: path.to_path_buf(),
        reason,
    };
    let file = File::open(path).map_err(|source| io_error("open", path, source))?;
    let mut reader = FileReader::try_new(BufReader::new(file), None)
        .map_err(|source| arrow("read the footer of", source))?;
    if reader.num_batches() != batch_rows.len() {
        return Err(mismatch(format!(
            "{} batches in the file, {} recorded",
            reader.num_batches(),
            batch_rows.len()
        )));
    }
    let end = offset.saturating_add(limit.min(MAX_PAGE_ROWS));
    let mut page = Vec::new();
    let mut writer = StreamWriter::try_new(&mut page, &reader.schema())
        .map_err(|source| arrow("write a page of", source))?;
    let mut start = 0u64;
    for (index, &rows) in batch_rows.iter().enumerate() {
        let batch_end = start.saturating_add(rows);
        if start >= end {
            break;
        }
        if batch_end > offset {
            reader
                .set_index(index)
                .map_err(|source| arrow("seek in", source))?;
            let batch = match reader.next() {
                Some(Ok(batch)) => batch,
                Some(Err(source)) => return Err(arrow("read a batch of", source)),
                None => return Err(mismatch(format!("batch {index} is missing"))),
            };
            if batch.num_rows() as u64 != rows {
                return Err(mismatch(format!(
                    "batch {index} holds {} rows, {rows} recorded",
                    batch.num_rows()
                )));
            }
            let from = offset.saturating_sub(start);
            let to = rows.min(end - start);
            writer
                .write(&batch.slice(to_usize(from), to_usize(to - from)))
                .map_err(|source| arrow("write a page of", source))?;
        }
        start = batch_end;
    }
    writer
        .finish()
        .map_err(|source| arrow("write a page of", source))?;
    drop(writer);
    Ok(page)
}

/// Checks that the file at `path` is an Arrow IPC file whose footer reads.
pub fn check(path: &Path) -> Result<(), ArtifactError> {
    let file = File::open(path).map_err(|source| io_error("open", path, source))?;
    FileReader::try_new(BufReader::new(file), None)
        .map(drop)
        .map_err(|source| ArtifactError::Arrow {
            action: "read the footer of",
            path: path.to_path_buf(),
            source,
        })
}

/// Refuses a query ID that could not be a plain file name of the directory.
fn check_stem(stem: &str) -> Result<(), ArtifactError> {
    if !stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        Ok(())
    } else {
        Err(ArtifactError::InvalidName(stem.to_owned()))
    }
}

fn sync_dir(dir: &Path) -> Result<(), ArtifactError> {
    File::open(dir)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| io_error("sync", dir, source))
}

fn to_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

fn io_error(action: &'static str, path: &Path, source: io::Error) -> ArtifactError {
    ArtifactError::Io {
        action,
        path: path.to_path_buf(),
        source,
    }
}
