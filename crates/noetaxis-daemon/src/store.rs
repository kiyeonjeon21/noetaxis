//! The workspace store: one SQLite database in WAL mode in the state
//! directory, [`DATABASE_FILE`].
//!
//! [`Store::open`] creates the database file with mode 0600 before SQLite
//! opens it, so the `-wal` and `-shm` files SQLite creates next to it get the
//! same mode.
//! It reads the recorded schema version before it writes anything, refuses a
//! database of a newer version or one that is not a store, leaving it as it
//! was, and then sets every connection setting explicitly:
//!
//! - `journal_mode=wal`;
//! - `synchronous=FULL` ([`SYNCHRONOUS_FULL`]): every commit syncs the WAL,
//!   so a committed transaction does not depend on a later checkpoint;
//! - `foreign_keys=ON`;
//! - a busy timeout of [`BUSY_TIMEOUT`], so a write waits for another
//!   connection's write instead of failing at once;
//! - `wal_autocheckpoint` of [`WAL_AUTOCHECKPOINT_PAGES`] pages and
//!   `journal_size_limit` of [`JOURNAL_SIZE_LIMIT_BYTES`] bytes, which bound
//!   how far the WAL file grows once no reader holds an old snapshot.
//!
//! Each missing step of [`MIGRATIONS`] is then applied in its own immediate
//! transaction that also records its version and when it was applied in
//! `schema_migrations`; a step another process applied meanwhile is skipped.
//!
//! A store holds one writer connection and one read-only connection, each
//! behind its own lock, so a read never waits for a write of this store.

mod migrations;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};

pub use migrations::{MIGRATIONS, Migration, SCHEMA_VERSION};

use crate::state_dir::{self, StateDirError};

/// The name of the database file in the state directory.
pub const DATABASE_FILE: &str = "store.sqlite3";

/// How long a statement waits for another connection's lock before it fails
/// as busy.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The value `PRAGMA synchronous` reads back for `FULL`.
pub const SYNCHRONOUS_FULL: i64 = 2;

/// The WAL size, in pages, past which a commit runs a passive checkpoint.
pub const WAL_AUTOCHECKPOINT_PAGES: i64 = 1000;

/// The size, in bytes, the WAL file is truncated to when it is reset after a
/// checkpoint.
pub const JOURNAL_SIZE_LIMIT_BYTES: i64 = 8 * 1024 * 1024;

/// Everything that can go wrong with the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The state directory or the database file could not be prepared.
    #[error(transparent)]
    StateDir(#[from] StateDirError),

    /// SQLite failed.
    #[error("store {}: cannot {action}: {source}", path.display())]
    Sqlite {
        /// What was being done.
        action: String,
        /// The database file.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: rusqlite::Error,
    },

    /// The database records a schema version newer than this binary
    /// supports; it was left unchanged.
    #[error(
        "store {} has schema version {found}, newer than version {supported} \
         that this noetaxisd supports; use a newer noetaxisd",
        path.display()
    )]
    NewerVersion {
        /// The database file.
        path: PathBuf,
        /// The version the database records.
        found: i64,
        /// The newest version this binary supports, [`SCHEMA_VERSION`].
        supported: u32,
    },

    /// The file is a database without a store schema; it was left
    /// unchanged.
    #[error(
        "{} is a SQLite database without a noetaxisd schema, not a noetaxisd store",
        path.display()
    )]
    NotAStore {
        /// The database file.
        path: PathBuf,
    },

    /// SQLite kept another journal mode than WAL.
    #[error("store {}: the journal mode stays {mode} instead of wal", path.display())]
    JournalMode {
        /// The database file.
        path: PathBuf,
        /// The journal mode SQLite reported.
        mode: String,
    },

    /// A thread panicked while it held a connection of the store.
    #[error(
        "store {}: a connection is unusable after a thread failed while using it",
        path.display()
    )]
    Poisoned {
        /// The database file.
        path: PathBuf,
    },
}

/// A migration step as the store recorded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedMigration {
    /// The schema version of the step.
    pub version: u32,
    /// When it was applied, in Unix milliseconds.
    pub applied_at: i64,
}

/// The workspace store of one state directory, open and migrated.
#[derive(Debug)]
pub struct Store {
    state_dir: PathBuf,
    path: PathBuf,
    writer: Mutex<Connection>,
    reader: Mutex<Connection>,
}

impl Store {
    /// Opens the store in `state_dir`, creating the directory (mode 0700) and
    /// the database file (mode 0600) when they do not exist, and migrates it
    /// to [`SCHEMA_VERSION`].
    ///
    /// A database of a newer schema version is refused with
    /// [`StoreError::NewerVersion`], and a database that is not a store with
    /// [`StoreError::NotAStore`]; neither is written to.
    pub fn open(state_dir: &Path) -> Result<Self, StoreError> {
        state_dir::create(state_dir)?;
        let path = state_dir.join(DATABASE_FILE);
        drop(state_dir::create_private_file(&path)?);

        let mut writer = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|source| sqlite_error(&path, "open the database", source))?;
        writer
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(|source| sqlite_error(&path, "set the busy timeout", source))?;
        // Nothing is written before the version is known to be supported, not
        // even the checkpoint SQLite runs when the last connection to a WAL
        // database closes.
        set_checkpoint_on_close(&writer, &path, false)?;
        let found = recorded_version(&writer)
            .map_err(|source| sqlite_error(&path, "read the schema version", source))?;
        if found > i64::from(SCHEMA_VERSION) {
            return Err(newer_version(&path, found));
        }
        if found == 0 {
            let has_schema: bool = writer
                .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema)", [], |row| {
                    row.get(0)
                })
                .map_err(|source| sqlite_error(&path, "read the schema", source))?;
            if has_schema {
                return Err(StoreError::NotAStore { path });
            }
        }

        set_checkpoint_on_close(&writer, &path, true)?;
        configure(&writer, &path)?;
        migrate(&mut writer, &path, found)?;
        for suffix in ["-wal", "-shm"] {
            let mut side = path.clone().into_os_string();
            side.push(suffix);
            let side = PathBuf::from(side);
            if side.exists() {
                state_dir::restrict(&side)?;
            }
        }

        let reader = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|source| sqlite_error(&path, "open the read connection", source))?;
        reader
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(|source| sqlite_error(&path, "set the busy timeout", source))?;

        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            path,
            writer: Mutex::new(writer),
            reader: Mutex::new(reader),
        })
    }

    /// The state directory the store lives in.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// The database file.
    pub fn database_path(&self) -> &Path {
        &self.path
    }

    /// The schema version the database records.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        let reader = self.reader()?;
        recorded_version(&reader)
            .map_err(|source| sqlite_error(&self.path, "read the schema version", source))
    }

    /// The migration steps the database records, by version.
    pub fn applied_migrations(&self) -> Result<Vec<AppliedMigration>, StoreError> {
        let reader = self.reader()?;
        let read = || -> rusqlite::Result<Vec<AppliedMigration>> {
            let mut statement = reader
                .prepare("SELECT version, applied_at FROM schema_migrations ORDER BY version")?;
            statement
                .query_map([], |row| {
                    Ok(AppliedMigration {
                        version: row.get(0)?,
                        applied_at: row.get(1)?,
                    })
                })?
                .collect()
        };
        read().map_err(|source| sqlite_error(&self.path, "read the applied migrations", source))
    }

    /// The names of the tables of the database, sorted, without SQLite's own.
    pub fn table_names(&self) -> Result<Vec<String>, StoreError> {
        let reader = self.reader()?;
        let read = || -> rusqlite::Result<Vec<String>> {
            let mut statement = reader.prepare(
                "SELECT name FROM sqlite_schema \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )?;
            statement.query_map([], |row| row.get(0))?.collect()
        };
        read().map_err(|source| sqlite_error(&self.path, "read the table names", source))
    }

    /// The journal mode of the database, `wal`.
    pub fn journal_mode(&self) -> Result<String, StoreError> {
        self.writer_pragma("journal_mode")
    }

    /// The `synchronous` setting of the writer connection, as SQLite reads it
    /// back: [`SYNCHRONOUS_FULL`].
    pub fn synchronous(&self) -> Result<i64, StoreError> {
        self.writer_pragma("synchronous")
    }

    /// Whether the writer connection enforces foreign keys.
    pub fn foreign_keys(&self) -> Result<bool, StoreError> {
        self.writer_pragma("foreign_keys")
    }

    /// The busy timeout of the writer connection, in milliseconds.
    pub fn busy_timeout_millis(&self) -> Result<i64, StoreError> {
        self.writer_pragma("busy_timeout")
    }

    /// The `wal_autocheckpoint` setting of the writer connection, in pages.
    pub fn wal_autocheckpoint(&self) -> Result<i64, StoreError> {
        self.writer_pragma("wal_autocheckpoint")
    }

    /// The `journal_size_limit` setting of the writer connection, in bytes.
    pub fn journal_size_limit(&self) -> Result<i64, StoreError> {
        self.writer_pragma("journal_size_limit")
    }

    fn writer_pragma<T: rusqlite::types::FromSql>(&self, name: &str) -> Result<T, StoreError> {
        let writer = self.writer()?;
        writer
            .pragma_query_value(None, name, |row| row.get(0))
            .map_err(|source| sqlite_error(&self.path, format!("read PRAGMA {name}"), source))
    }

    fn writer(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.writer.lock().map_err(|_| self.poisoned())
    }

    fn reader(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.reader.lock().map_err(|_| self.poisoned())
    }

    fn poisoned(&self) -> StoreError {
        StoreError::Poisoned {
            path: self.path.clone(),
        }
    }
}

/// Lets SQLite checkpoint the WAL when `connection` closes as the last one,
/// or not.
fn set_checkpoint_on_close(
    connection: &Connection,
    path: &Path,
    enabled: bool,
) -> Result<(), StoreError> {
    connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, !enabled)
        .map(drop)
        .map_err(|source| sqlite_error(path, "set the checkpoint on close", source))
}

/// Sets every connection setting of the writer, after the version check.
fn configure(connection: &Connection, path: &Path) -> Result<(), StoreError> {
    let mode: String = connection
        .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
        .map_err(|source| sqlite_error(path, "set WAL mode", source))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::JournalMode {
            path: path.to_path_buf(),
            mode,
        });
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(|source| sqlite_error(path, "set synchronous to FULL", source))?;
    connection
        .pragma_update(None, "foreign_keys", true)
        .map_err(|source| sqlite_error(path, "enable foreign keys", source))?;
    connection
        .pragma_update(None, "wal_autocheckpoint", WAL_AUTOCHECKPOINT_PAGES)
        .map_err(|source| sqlite_error(path, "set the WAL autocheckpoint", source))?;
    connection
        .pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)
        .map_err(|source| sqlite_error(path, "set the journal size limit", source))?;
    Ok(())
}

/// Applies every step above `found`, each in its own immediate transaction
/// that reads the version again, so a step another connection applied in
/// the meantime is skipped.
fn migrate(connection: &mut Connection, path: &Path, found: i64) -> Result<(), StoreError> {
    for step in MIGRATIONS
        .iter()
        .filter(|step| i64::from(step.version) > found)
    {
        let action = |what: &str| format!("{what} migration {}", step.version);
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error(path, action("begin"), source))?;
        let current = recorded_version(&transaction)
            .map_err(|source| sqlite_error(path, "read the schema version", source))?;
        if current > i64::from(SCHEMA_VERSION) {
            return Err(newer_version(path, current));
        }
        if current >= i64::from(step.version) {
            continue;
        }
        transaction
            .execute_batch(step.sql)
            .map_err(|source| sqlite_error(path, action("apply"), source))?;
        transaction
            .execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![step.version, unix_millis()],
            )
            .map_err(|source| sqlite_error(path, action("record"), source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error(path, action("commit"), source))?;
    }
    Ok(())
}

/// The highest version in `schema_migrations`, or 0 when the table does not
/// exist or is empty.
fn recorded_version(connection: &Connection) -> rusqlite::Result<i64> {
    let has_table: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema \
         WHERE type = 'table' AND name = 'schema_migrations')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(0);
    }
    connection.query_row(
        "SELECT coalesce(max(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )
}

/// The current time in Unix milliseconds, or 0 for a clock before 1970.
fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

fn newer_version(path: &Path, found: i64) -> StoreError {
    StoreError::NewerVersion {
        path: path.to_path_buf(),
        found,
        supported: SCHEMA_VERSION,
    }
}

fn sqlite_error(path: &Path, action: impl Into<String>, source: rusqlite::Error) -> StoreError {
    StoreError::Sqlite {
        action: action.into(),
        path: path.to_path_buf(),
        source,
    }
}
