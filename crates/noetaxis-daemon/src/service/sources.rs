//! The source operations of the service: registering, listing, showing,
//! removing and discovering the data sources of a workspace.
//!
//! # Kinds and locations
//!
//! A source is one of the six kinds of [`SourceKind`].
//! A `sqlite` or `duckdb` source is the absolute path of a database file; a
//! `csv`, `parquet` or `json` source is the absolute path of a file with that
//! extension or of a directory, whose files of that extension directly inside
//! it, in the order of their names, are its tables (a name that is not UTF-8
//! is skipped); a `postgres` source is a `postgres://` or `postgresql://` URL.
//! Each source opens through [`noetaxis_core::route()`] and the connector it
//! picks, read-only, on a blocking thread; a PostgreSQL source opens with
//! [`PostgresConnector::from_config_with_env`] and an environment that holds
//! nothing, so the daemon never connects with its own `PGPASSWORD`.
//!
//! # Credentials
//!
//! Only a PostgreSQL source takes a credential.
//! The store keeps a [`SecretRef`], never a password:
//!
//! - an `env` or `file` credential is kept as the reference given, and read
//!   each time the source opens;
//! - a `password` credential, or a password in the URL, which the core's URL
//!   parser splits off before anything is stored, logged, fingerprinted or
//!   recorded, is stored in the secret backend as an item of its own, whose
//!   ID ([`ITEM_PREFIX`] and a fresh minted body) the reference names.
//!
//! An `env` or `file` credential is read from the daemon's own environment
//! and file system and sent to the server of the URL, so only a client of
//! the local listener, which runs as the daemon's user, may give one.
//! A registration from an enrolled device on the remote listener
//! ([`Caller::Device`]) with such a credential is refused with
//! `invalid_request` before anything else is done: the key is not looked
//! up, the credential is not read and no connection is attempted.
//! Otherwise a device could name any server it controls and receive the
//! daemon's environment variables and files, its TLS key and local token
//! included, as a password.
//! A device gives a password with a `password` credential or in the URL.
//!
//! # The state directory
//!
//! No source may read the daemon's own state directory, whoever registers
//! it: the store, the graphs, the artifacts, the stored secrets, the TLS key
//! and the local token are all there.
//! A path location, and each data file of a `csv`, `parquet` or `json`
//! directory, is canonicalized and compared with the canonicalized state
//! directory component by component, so a symbolic link or a `..` segment
//! counts by where it leads.
//! A registration that resolves into it is refused with `invalid_request`
//! before anything is looked up, read or stored, and a registered source
//! that resolves into it later, for example through a link retargeted after
//! its registration, is refused with `source_unavailable` each time it
//! opens, for discovery and for a query, before any connector is built.
//! The check and the opening are two steps, so a link retargeted between
//! them is caught at the next opening.
//!
//! # Registering
//!
//! The request is checked first (kind, absolute path, URL, and the
//! credential's form against the [`Caller`]), then whether its location
//! resolves into the state directory, then, in order:
//! the idempotency key is looked up and a known key answered with its stored
//! response; the workspace and the name are checked; the credential is
//! resolved; the source is opened; a supplied password is stored in the
//! backend; and the keyed write commits the source with its
//! `source.registered` event.
//! When that write fails, or answers an earlier write of the same key, the
//! password stored for it is deleted again, so a refused registration leaves
//! no source, no event and no secret.
//! The fingerprint of the request holds the name, the kind, the
//! password-free location and the kind and reference of the credential, never
//! a password.
//!
//! # Graphs
//!
//! Each source has its own graph file, `<SOURCE_ID>.sqlite3` in the
//! [`GRAPHS_DIR`] directory of the state directory, written by the core's
//! [`GraphStore`] as `noetaxis discover --graph` writes one, so the sources of
//! a workspace never share or overwrite a graph.
//! Discovery runs under a lock of its source: a known key is answered with its
//! stored response, else the source opens, its tables are discovered and
//! recorded as the next revision of its graph, and the `source.discovered`
//! event commits with the key.
//! Showing a source reads the latest revision of its graph, when it has one.
//! Removing a source commits its removal and event, then deletes the secret
//! the daemon stored for it and its graph file with the `-wal` and `-shm`
//! files beside it.
//! A crash between the two leaves files that [`SourceHost::prepare`] sweeps
//! when the daemon starts: graph files and stored secret files whose source no
//! longer exists. Items of the macOS Keychain cannot be listed through the
//! backend, so such a leftover item stays there.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use noetaxis_core::duckdb::DuckDbConnector;
use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::graph::{Node, NodeKind};
use noetaxis_core::intelligence::ProfileOptions;
use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{
    Connection, Connector, Engine, QueryOptions, Secret, SourceConfig, SourceMetadata,
    TableMetadata, route,
};
use noetaxis_protocol::{
    self as protocol, CredentialRef, DiscoverSourceRequest, DiscoverSourceResponse, ErrorBody,
    ErrorCode, GraphEndpoint, GraphRelationship, GraphTable, IdempotencyKey, ListSourcesResponse,
    RegisterSourceRequest, RegisterSourceResponse, RemoveSourceResponse, ShowSourceResponse,
    SourceCredential, SourceGraph,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio::task;

use super::{
    Service, event_seq, fingerprint, internal, lock, parse_response, parse_workspace_id, render,
    store_error, to_value,
};
use crate::id::SourceId;
use crate::logging::Redactor;
use crate::secret::file::SECRETS_DIR;
use crate::secret::{BackendKind, Resolver, SecretError, SecretRef, check_item_id};
use crate::state_dir::{self, GRAPHS_DIR, StateDirError};
use crate::store::{self, KeyedWrite, NewSource, SourceDiscovery, SourceKind, Store, StoreError};

/// The prefix of the ID of every secret item the daemon stores for a source.
pub const ITEM_PREFIX: &str = "pw_";

/// The extension of a graph file.
const GRAPH_EXTENSION: &str = ".sqlite3";

/// The files SQLite keeps beside a database in WAL mode.
const SIDECARS: [&str; 2] = ["-wal", "-shm"];

/// What the source operations need beside the store: the resolver of
/// credentials with its secret backend, the log's redactor, the graph
/// directory and the lock of each source.
#[derive(Debug)]
pub struct SourceHost {
    secrets: Resolver,
    redactor: Redactor,
    state_dir: PathBuf,
    graphs_dir: PathBuf,
    locks: Mutex<HashMap<SourceId, Arc<AsyncMutex<()>>>>,
}

/// What [`SourceHost::prepare`] deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Swept {
    /// Graph files, sidecars included, of sources that no longer exist.
    pub graph_files: usize,
    /// Stored secret files of sources that no longer exist.
    pub secret_files: usize,
}

/// Everything that can go wrong while preparing the source host.
#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    /// The store could not be read.
    #[error(transparent)]
    Store(#[from] StoreError),

    /// The graph directory could not be created.
    #[error(transparent)]
    StateDir(#[from] StateDirError),

    /// A directory could not be read or a leftover file removed.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The path at fault.
        path: PathBuf,
        /// The underlying cause.
        #[source]
        source: io::Error,
    },
}

impl SourceHost {
    /// The source host of the state directory `state_dir`, resolving
    /// credentials with `secrets` and registering each password it handles
    /// with `redactor`.
    pub fn new(secrets: Resolver, redactor: Redactor, state_dir: &Path) -> Self {
        Self {
            secrets,
            redactor,
            state_dir: state_dir.to_path_buf(),
            graphs_dir: state_dir.join(GRAPHS_DIR),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// The graph file of the source `id`.
    pub fn graph_path(&self, id: &SourceId) -> PathBuf {
        self.graphs_dir.join(format!("{id}{GRAPH_EXTENSION}"))
    }

    /// Creates the graph directory (0700) and deletes what removed sources
    /// left: graph files and their sidecars, and the stored secret files the
    /// daemon wrote, whose source is in no workspace of `store`.
    ///
    /// It runs when the daemon starts, before any request, so no
    /// registration or removal is under way.
    pub fn prepare(&self, store: &Store) -> Result<Swept, PrepareError> {
        state_dir::create_private_dir(&self.graphs_dir)?;
        let mut live = HashSet::new();
        let mut items = HashSet::new();
        for workspace in store.workspaces()? {
            for source in store.sources(&workspace.id)? {
                if let Some(SecretRef::Stored {
                    backend: BackendKind::File,
                    item_id,
                }) = reference(&source)
                {
                    items.insert(item_id);
                }
                live.insert(source.id.as_str().to_owned());
            }
        }
        let mut swept = Swept::default();
        for name in file_names(&self.graphs_dir)? {
            if graph_source(&name).is_some_and(|id| !live.contains(id)) {
                remove(&self.graphs_dir.join(&name))?;
                swept.graph_files += 1;
            }
        }
        let secrets_dir = self.state_dir.join(SECRETS_DIR);
        if secrets_dir.is_dir() {
            for name in file_names(&secrets_dir)? {
                let ours = name.starts_with(ITEM_PREFIX) && check_item_id(&name).is_ok();
                if ours && !items.contains(&name) {
                    remove(&secrets_dir.join(&name))?;
                    swept.secret_files += 1;
                }
            }
        }
        Ok(swept)
    }

    /// Takes the lock of the source `id`, which discovery, removal and the
    /// approval of a correction to its graph hold.
    pub(super) async fn lock(&self, id: &SourceId) -> OwnedMutexGuard<()> {
        let mutex = Arc::clone(lock(&self.locks).entry(id.clone()).or_default());
        mutex.lock_owned().await
    }

    /// Forgets the lock of the removed source `id`.
    fn forget(&self, id: &SourceId) {
        lock(&self.locks).remove(id);
    }

    /// The resolver of the credentials of the sources.
    pub(super) fn secrets(&self) -> Resolver {
        self.secrets.clone()
    }

    /// The state directory, into which no source may resolve.
    pub(super) fn state_dir(&self) -> PathBuf {
        self.state_dir.clone()
    }
}

/// The core configurations that open the registered source `source`, its
/// credential read through `secrets`, as discovery opens it; a file kind's
/// directory is read now, so this runs on a blocking thread.
/// A source that resolves into the state directory `state_dir` is refused
/// with `source_unavailable`.
pub(super) fn source_configs(
    secrets: &Resolver,
    state_dir: &Path,
    source: &store::Source,
) -> Result<Vec<SourceConfig>, ErrorBody> {
    let secret = reference(source)
        .map(|reference| secrets.resolve(&reference).map_err(secret_error))
        .transpose()?;
    Target::of(source).configs(secret, state_dir)
}

/// The engine a source of `kind` runs on: SQLite and PostgreSQL natively,
/// every other kind in embedded DuckDB.
pub(super) fn engine_of(kind: SourceKind) -> Engine {
    match kind {
        SourceKind::Sqlite => Engine::Sqlite,
        SourceKind::Postgres => Engine::Postgres,
        SourceKind::DuckDb | SourceKind::Csv | SourceKind::Parquet | SourceKind::Json => {
            Engine::DuckDb
        }
    }
}

/// The names of the entries of the directory `dir`; a name that is not UTF-8
/// is left out.
fn file_names(dir: &Path) -> Result<Vec<String>, PrepareError> {
    let io_error = |source| PrepareError::Io {
        action: "read the directory",
        path: dir.to_path_buf(),
        source,
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error)? {
        if let Ok(name) = entry.map_err(io_error)?.file_name().into_string() {
            names.push(name);
        }
    }
    Ok(names)
}

fn remove(path: &Path) -> Result<(), PrepareError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(PrepareError::Io {
            action: "remove",
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The graph file `path` and its sidecars.
fn graph_files(path: &Path) -> Vec<PathBuf> {
    std::iter::once(path.to_path_buf())
        .chain(SIDECARS.iter().map(|sidecar| {
            let mut name = path.as_os_str().to_os_string();
            name.push(sidecar);
            PathBuf::from(name)
        }))
        .collect()
}

/// The source ID of the graph file or sidecar named `name`, or `None` for a
/// name that is not one.
fn graph_source(name: &str) -> Option<&str> {
    let database = SIDECARS
        .iter()
        .find_map(|sidecar| name.strip_suffix(sidecar))
        .unwrap_or(name);
    let id = database.strip_suffix(GRAPH_EXTENSION)?;
    SourceId::parse(id).ok().map(|_| id)
}

/// Who asks the service to register a source; see "Credentials" in the
/// module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// A client of the local listener, with the local token: it runs as
    /// the daemon's user and may name the daemon's environment variables
    /// and files.
    Local,
    /// An enrolled device on the remote listener: it may not make the
    /// daemon read its own environment or files.
    Device,
}

/// A credential of a registration, checked.
enum Credential {
    /// The source needs none.
    None,
    /// A reference the store keeps as given.
    Reference(SecretRef),
    /// A password the backend stores.
    Password(Secret),
}

/// A registration request, checked: what the store keeps, and the
/// credential.
struct Registration {
    name: String,
    kind: SourceKind,
    location: String,
    credential: Credential,
}

impl Registration {
    /// The fingerprint parameters of the request: the name, the kind, the
    /// password-free location and the credential's kind and reference.
    fn parameters(&self, workspace_id: &str) -> Value {
        let credential = match &self.credential {
            Credential::None => Value::Null,
            Credential::Reference(reference) => {
                serde_json::to_value(reference).unwrap_or(Value::Null)
            }
            Credential::Password(_) => json!({ "type": "password" }),
        };
        json!({
            "workspace_id": workspace_id,
            "body": {
                "name": self.name,
                "kind": self.kind.as_str(),
                "location": self.location,
                "credential": credential,
            },
        })
    }
}

/// A source as its connector opens it.
pub(super) struct Target {
    name: String,
    kind: SourceKind,
    location: String,
}

impl Target {
    pub(super) fn of(source: &store::Source) -> Self {
        Self {
            name: source.name.clone(),
            kind: source.kind,
            location: source.location.clone(),
        }
    }

    /// The refusal of a source that cannot be opened, naming it and, for a
    /// file kind, its path.
    ///
    /// A PostgreSQL source is named by its name only: its location is a
    /// connection string with a user name, and the core's connection errors
    /// already name its `host:port/database`.
    fn unavailable(&self, cause: impl fmt::Display) -> ErrorBody {
        let message = match self.kind {
            SourceKind::Postgres => format!("source {} cannot be opened: {cause}", self.name),
            _ => format!(
                "source {} ({}) cannot be opened: {cause}",
                self.name, self.location
            ),
        };
        ErrorBody::new(ErrorCode::SourceUnavailable, message)
    }

    /// Whether the source has a path location: every kind but PostgreSQL.
    fn reads_a_path(&self) -> bool {
        self.kind != SourceKind::Postgres
    }

    /// Whether the source has a file kind, whose location may be a
    /// directory of data files.
    fn reads_data_files(&self) -> bool {
        matches!(
            self.kind,
            SourceKind::Csv | SourceKind::Parquet | SourceKind::Json
        )
    }

    /// Whether the source would read a path that resolves into the state
    /// directory `state_dir`, checked on registration: its location, or a
    /// data file of its directory.
    ///
    /// A location whose data files cannot be listed reads none; registering
    /// it is refused afterwards as it always was.
    fn reaches_state_dir(&self, state_dir: &Path) -> bool {
        if !self.reads_a_path() {
            return false;
        }
        if resolves_into(state_dir, Path::new(&self.location)) {
            return true;
        }
        self.reads_data_files()
            && self.data_files().is_ok_and(|files| {
                files
                    .iter()
                    .any(|file| resolves_into(state_dir, Path::new(file)))
            })
    }

    /// The refusal of a source that resolves into the state directory when
    /// it opens.
    fn contained(&self) -> ErrorBody {
        self.unavailable(STATE_DIR_REFUSAL)
    }

    /// The core configurations of the source, with the password `secret`
    /// for PostgreSQL; a file kind's directory is read now.
    ///
    /// A source whose location, or a data file of its directory, resolves
    /// into the state directory `state_dir` is refused with
    /// `source_unavailable` before any configuration is built: see
    /// [`resolves_into`].
    fn configs(
        &self,
        secret: Option<Secret>,
        state_dir: &Path,
    ) -> Result<Vec<SourceConfig>, ErrorBody> {
        if self.reads_a_path() && resolves_into(state_dir, Path::new(&self.location)) {
            return Err(self.contained());
        }
        let config = |kind, location: &str| {
            SourceConfig::new(self.name.as_str(), kind, location)
                .map_err(|error| ErrorBody::new(ErrorCode::InvalidRequest, error.to_string()))
        };
        Ok(match self.kind {
            SourceKind::Sqlite => vec![config(noetaxis_core::SourceKind::Sqlite, &self.location)?],
            SourceKind::DuckDb => vec![config(noetaxis_core::SourceKind::DuckDb, &self.location)?],
            SourceKind::Postgres => {
                let config = config(noetaxis_core::SourceKind::Postgres, &self.location)?;
                vec![match secret {
                    Some(secret) => config.with_credential(secret),
                    None => config,
                }]
            }
            SourceKind::Csv | SourceKind::Parquet | SourceKind::Json => {
                let files = self.data_files()?;
                if files
                    .iter()
                    .any(|file| resolves_into(state_dir, Path::new(file)))
                {
                    return Err(self.contained());
                }
                files
                    .iter()
                    .map(|file| config(noetaxis_core::SourceKind::File, file))
                    .collect::<Result<_, _>>()?
            }
        })
    }

    /// The data files of a `csv`, `parquet` or `json` source: the file of
    /// its location, or the files of that extension directly inside its
    /// directory, sorted by name.
    fn data_files(&self) -> Result<Vec<String>, ErrorBody> {
        let extension = self.kind.as_str();
        let path = Path::new(&self.location);
        let metadata = fs::metadata(path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                self.unavailable("no such file or directory")
            } else {
                self.unavailable(error)
            }
        })?;
        if !metadata.is_dir() {
            if has_extension(path, extension) {
                return Ok(vec![self.location.clone()]);
            }
            return Err(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!(
                    "the location of {extension} source {} must be a .{extension} file or a \
                     directory of them",
                    self.name
                ),
            ));
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(path).map_err(|error| self.unavailable(error))? {
            let file = entry.map_err(|error| self.unavailable(error))?.path();
            if has_extension(&file, extension)
                && file.is_file()
                && let Some(file) = file.to_str()
            {
                files.push(file.to_owned());
            }
        }
        files.sort();
        if files.is_empty() {
            return Err(self.unavailable(format!("the directory holds no .{extension} file")));
        }
        Ok(files)
    }

    /// The file stems of `configs` that name the views of their data files.
    fn stems(configs: &[SourceConfig]) -> Vec<String> {
        configs
            .iter()
            .filter(|config| config.kind() == noetaxis_core::SourceKind::File)
            .filter_map(|config| Path::new(config.location()).file_stem())
            .map(|stem| stem.to_string_lossy().into_owned())
            .collect()
    }

    /// Opens `configs` read-only on the engine the router picks and runs
    /// `work` on the connection; runs on a blocking thread.
    pub(super) fn with_connection<T>(
        &self,
        configs: Vec<SourceConfig>,
        work: impl FnOnce(&mut dyn Connection) -> Result<T, ErrorBody>,
    ) -> Result<T, ErrorBody> {
        let engine = route(&configs)
            .map_err(|error| self.unavailable(error))?
            .engine();
        match engine {
            Engine::Sqlite => self.run(SqliteConnector::from_configs(configs), work),
            Engine::DuckDb => self.run(DuckDbConnector::from_configs(configs), work),
            Engine::Postgres => {
                let mut configs = configs.into_iter();
                let (Some(config), None) = (configs.next(), configs.next()) else {
                    return Err(self.unavailable("a PostgreSQL source is one URL"));
                };
                // The daemon's own environment, PGPASSWORD included, never
                // supplies a password.
                self.run(
                    PostgresConnector::from_config_with_env(config, |_| None),
                    work,
                )
            }
        }
    }

    fn run<C: Connector, T>(
        &self,
        connector: noetaxis_core::Result<C>,
        work: impl FnOnce(&mut dyn Connection) -> Result<T, ErrorBody>,
    ) -> Result<T, ErrorBody> {
        let mut connection = connector
            .and_then(|connector| connector.connect())
            .map_err(|error| self.unavailable(error))?;
        work(&mut connection)
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|found| found.to_str())
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

/// Why a source that resolves into the state directory is refused; it names
/// no path of the state directory and nothing of its files.
const STATE_DIR_REFUSAL: &str =
    "its location resolves into the daemon's state directory, which no source may read";

/// Whether the path `path` resolves into the state directory `state_dir`:
/// both are canonicalized, so a symbolic link or a `..` segment counts by
/// where it leads, and the canonical path is the state directory or lies
/// under it, compared component by component (a sibling such as
/// `state-other` is outside).
///
/// A path that does not exist resolves nowhere, so it is not inside; the
/// source that names it is refused as missing when it opens.
/// A state directory that cannot be canonicalized counts every existing
/// path as inside, so the check never lets a path through for that reason.
/// It reads the file system, so it runs on a blocking thread.
///
/// The check and the opening that follows are two steps: a link changed
/// between them is caught at the next opening, not at this one.
fn resolves_into(state_dir: &Path, path: &Path) -> bool {
    let Ok(path) = fs::canonicalize(path) else {
        return false;
    };
    match fs::canonicalize(state_dir) {
        Ok(state_dir) => path.starts_with(state_dir),
        Err(_) => true,
    }
}

/// Every table of `metadata`, the views named in `stems` first in that
/// order, then every other table in discovery order, as `noetaxis discover`
/// orders them.
fn ordered_tables<'a>(metadata: &'a SourceMetadata, stems: &[String]) -> Vec<&'a TableMetadata> {
    let mut tables: Vec<&TableMetadata> = metadata.tables().collect();
    tables.sort_by_key(|table| {
        stems
            .iter()
            .position(|stem| stem == table.id.name())
            .unwrap_or(usize::MAX)
    });
    tables
}

/// The credential reference the store keeps for `source`, if it has one the
/// daemon wrote.
pub(super) fn reference(source: &store::Source) -> Option<SecretRef> {
    source
        .credential
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

/// The protocol form of a store source.
pub(super) fn protocol_source(record: &store::Source) -> protocol::Source {
    let credential =
        record
            .credential
            .as_ref()
            .map(|value| match serde_json::from_value(value.clone()) {
                Ok(SecretRef::Env { name }) => CredentialRef::Env { name },
                Ok(SecretRef::File { path }) => CredentialRef::File {
                    path: path.display().to_string(),
                },
                Ok(SecretRef::Stored { backend, .. }) => CredentialRef::Stored {
                    backend: backend.as_str().to_owned(),
                },
                Err(_) => CredentialRef::Unknown,
            });
    protocol::Source {
        id: record.id.as_str().to_owned(),
        workspace_id: record.workspace_id.as_str().to_owned(),
        name: record.name.clone(),
        kind: record.kind.as_str().to_owned(),
        location: record.location.clone(),
        credential,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

/// The source ID `text`; a text that is not one names no source.
pub(super) fn parse_source_id(text: &str) -> Result<SourceId, ErrorBody> {
    SourceId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownSource,
            format!("no source has the ID {text}"),
        )
    })
}

/// The refusal for a credential that cannot be read or stored; a reference
/// that is malformed is the client's to fix.
fn secret_error(error: SecretError) -> ErrorBody {
    let code = match error {
        SecretError::InvalidEnvName { .. } | SecretError::FileNotAbsolute { .. } => {
            ErrorCode::InvalidRequest
        }
        _ => ErrorCode::SecretUnavailable,
    };
    ErrorBody::new(code, error.to_string())
}

fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, message)
}

fn discovery_failed(name: &str, cause: impl fmt::Display) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::DiscoveryFailed,
        format!("discovery of source {name} failed: {cause}"),
    )
}

/// Runs `work` on a blocking thread.
pub(super) async fn off_thread<T, F>(work: F) -> Result<T, ErrorBody>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ErrorBody> + Send + 'static,
{
    task::spawn_blocking(work)
        .await
        .map_err(|error| internal(format!("a source task failed: {error}")))?
}

/// The kind named `text`, or the refusal of an unsupported kind, which names
/// the kind only when it is a short plain word.
fn parse_kind(text: &str) -> Result<SourceKind, ErrorBody> {
    SourceKind::parse(text).ok_or_else(|| {
        let plain = !text.is_empty()
            && text.len() <= 32
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        let named = if plain {
            format!("the source kind `{text}`")
        } else {
            "the source kind".to_owned()
        };
        ErrorBody::new(
            ErrorCode::UnsupportedSourceKind,
            format!("{named} is not supported; the kinds are sqlite, duckdb, csv, parquet, json and postgres"),
        )
    })
}

/// A fresh item ID for a password the backend stores.
fn new_item_id() -> Result<String, ErrorBody> {
    let minted = SourceId::mint()
        .map_err(|error| internal(format!("cannot mint a secret item ID: {error}")))?;
    let body = minted
        .as_str()
        .split_once('_')
        .map_or(minted.as_str(), |(_, body)| body);
    Ok(format!("{ITEM_PREFIX}{body}"))
}

/// The graph of the latest revision of the graph file `path`, or `None`
/// before its first discovery.
fn read_graph(name: &str, path: &Path) -> Result<Option<SourceGraph>, ErrorBody> {
    if !path.is_file() {
        return Ok(None);
    }
    let unreadable = |cause: &dyn fmt::Display| {
        internal(format!(
            "the graph of source {name} cannot be read: {cause}"
        ))
    };
    let graph = match GraphStore::open_existing(path) {
        Ok(graph) => graph,
        // A removal deleted it meanwhile.
        Err(_) if !path.is_file() => return Ok(None),
        Err(error) => return Err(unreadable(&error)),
    };
    let view = graph.view().map_err(|error| unreadable(&error))?;
    let Some(revision) = view.revision else {
        return Ok(None);
    };
    let text = |node: &Node, key: &str| {
        node.properties
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| unreadable(&format!("node {} has no `{key}`", node.id)))
    };
    let endpoint = |node: &Node, key: &str| {
        let value = node.properties.get(key);
        let part = |part: &str| {
            value
                .and_then(|value| value.get(part))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| unreadable(&format!("node {} has no `{key}.{part}`", node.id)))
        };
        Ok::<_, ErrorBody>(GraphEndpoint {
            schema: part("schema")?,
            table: part("table")?,
            column: part("column")?,
        })
    };
    let mut tables = Vec::new();
    let mut relationships = Vec::new();
    for node in &view.nodes {
        match node.kind {
            NodeKind::Table => tables.push(GraphTable {
                schema: text(node, "schema")?,
                name: text(node, "name")?,
            }),
            NodeKind::Relationship => relationships.push(GraphRelationship {
                key: text(node, "key")?,
                from: endpoint(node, "from")?,
                to: endpoint(node, "to")?,
                kind: text(node, "kind")?,
                status: node.status.as_str().to_owned(),
                confidence: node
                    .confidence
                    .filter(|confidence| (0.0..=100.0).contains(confidence))
                    .map(|confidence| confidence.round() as u32),
            }),
            _ => {}
        }
    }
    Ok(Some(SourceGraph {
        revision: revision.number,
        tables,
        relationships,
    }))
}

impl Service {
    /// Every source of the workspace `workspace_id`, in the order they were
    /// registered.
    pub async fn list_sources(&self, workspace_id: &str) -> Result<ListSourcesResponse, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        self.blocking(move |store| {
            let sources = store.sources(&id).map_err(store_error)?;
            Ok(ListSourcesResponse {
                sources: sources.iter().map(protocol_source).collect(),
            })
        })
        .await
    }

    /// The source `source_id` with the latest revision of its graph.
    pub async fn show_source(&self, source_id: &str) -> Result<ShowSourceResponse, ErrorBody> {
        let id = parse_source_id(source_id)?;
        let source = self
            .blocking(move |store| store.source(&id).map_err(store_error))
            .await?;
        let path = self.sources.graph_path(&source.id);
        let name = source.name.clone();
        let graph = off_thread(move || read_graph(&name, &path)).await?;
        Ok(ShowSourceResponse {
            source: protocol_source(&source),
            graph,
        })
    }

    /// Registers a source in the workspace `workspace_id` under the
    /// idempotency key `key` for `caller`; see "Credentials" and
    /// "Registering" in the module documentation.
    pub async fn register_source(
        &self,
        workspace_id: &str,
        key: &IdempotencyKey,
        request: RegisterSourceRequest,
        caller: Caller,
    ) -> Result<RegisterSourceResponse, ErrorBody> {
        let name = request.name.clone();
        // A kind that is none of the six is not logged as sent.
        let kind = SourceKind::parse(&request.kind).map_or("", SourceKind::as_str);
        let mut location = None;
        let answer = self
            .register_checked(workspace_id, key, request, caller, &mut location)
            .await;
        match &answer {
            Ok(registered) => tracing::info!(
                source_id = %registered.source.id,
                workspace_id = %registered.source.workspace_id,
                name = %registered.source.name,
                kind = %registered.source.kind,
                location = %registered.source.location,
                seq = registered.seq,
                "source registered"
            ),
            Err(refusal) => tracing::info!(
                workspace_id,
                name = %name,
                kind,
                location = location.as_deref().unwrap_or(""),
                code = refusal.code.as_str(),
                "source registration refused"
            ),
        }
        answer
    }

    async fn register_checked(
        &self,
        workspace_id: &str,
        key: &IdempotencyKey,
        request: RegisterSourceRequest,
        caller: Caller,
        location: &mut Option<String>,
    ) -> Result<RegisterSourceResponse, ErrorBody> {
        let workspace = parse_workspace_id(workspace_id)?;
        let registration = self.check(request, caller)?;
        *location = Some(registration.location.clone());
        let target = Target {
            name: registration.name.clone(),
            kind: registration.kind,
            location: registration.location.clone(),
        };
        let state_dir = self.sources.state_dir.clone();
        if off_thread(move || Ok(target.reaches_state_dir(&state_dir))).await? {
            // The location is not echoed, as in `check`.
            return Err(invalid(format!(
                "{} source {} cannot be registered: {STATE_DIR_REFUSAL}",
                registration.kind, registration.name
            )));
        }
        let fingerprint = fingerprint(
            "register_source",
            registration.parameters(workspace.as_str()),
        );
        let key = key.as_str().to_owned();
        if let Some(response) = self.replayed(&key, &fingerprint).await? {
            return Ok(response);
        }

        let checked = (workspace.clone(), registration.name.clone());
        self.blocking(move |store| {
            let (workspace, name) = checked;
            let taken = store
                .sources(&workspace)
                .map_err(store_error)?
                .iter()
                .any(|source| source.name == name);
            if taken {
                return Err(store_error(StoreError::SourceNameTaken { workspace, name }));
            }
            Ok(())
        })
        .await?;

        let Registration {
            name,
            kind,
            location,
            credential,
        } = registration;
        let target = Target {
            name: name.clone(),
            kind,
            location: location.clone(),
        };
        let secrets = self.sources.secrets.clone();
        let state_dir = self.sources.state_dir.clone();
        let (reference, stored) = off_thread(move || {
            let secret = match &credential {
                Credential::None => None,
                Credential::Reference(reference) => {
                    Some(secrets.resolve(reference).map_err(secret_error)?)
                }
                Credential::Password(password) => Some(password.clone()),
            };
            let configs = target.configs(secret, &state_dir)?;
            target.with_connection(configs, |_| Ok(()))?;
            match credential {
                Credential::None => Ok((None, false)),
                Credential::Reference(reference) => Ok((Some(reference), false)),
                Credential::Password(password) => {
                    let item_id = new_item_id()?;
                    let reference = secrets.store(&item_id, &password).map_err(secret_error)?;
                    Ok((Some(reference), true))
                }
            }
        })
        .await?;

        let new = NewSource {
            name,
            kind,
            location,
            credential: reference.as_ref().map(to_value).transpose()?,
        };
        let written = self
            .blocking(move |store| {
                store
                    .register_source_keyed(&workspace, &new, &key, &fingerprint, |committed| {
                        render(&RegisterSourceResponse {
                            source: protocol_source(&committed.record),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await;
        let applied = matches!(written, Ok(KeyedWrite::Applied { .. }));
        if stored
            && !applied
            && let Some(reference) = reference
        {
            // No source refers to the password stored for this call.
            self.forget_secret(reference).await;
        }
        self.answer(&written?)
    }

    /// Checks a registration request of `caller` without touching the store,
    /// the source or a credential.
    fn check(
        &self,
        request: RegisterSourceRequest,
        caller: Caller,
    ) -> Result<Registration, ErrorBody> {
        let RegisterSourceRequest {
            name,
            kind,
            location,
            credential,
        } = request;
        if caller == Caller::Device {
            let form = match &credential {
                Some(SourceCredential::Env { .. }) => Some("an env credential"),
                Some(SourceCredential::File { .. }) => Some("a file credential"),
                Some(SourceCredential::Password { .. }) | None => None,
            };
            if let Some(form) = form {
                return Err(invalid(format!(
                    "an enrolled device cannot register source {name} with {form}, which the \
                     daemon would read from its own environment or files; give the password \
                     with a password credential instead"
                )));
            }
        }
        let kind = parse_kind(&kind)?;
        if name.trim().is_empty() {
            return Err(store_error(StoreError::EmptySourceName));
        }
        if kind == SourceKind::Postgres {
            let split = PostgresConnector::from_url_with_env(name.as_str(), &location, |_| None)
                .map_err(|error| {
                    invalid(format!(
                        "the location of postgres source {name} is not a PostgreSQL URL the \
                         daemon reads: {error}"
                    ))
                })?;
            let inline = split.config().credential().cloned();
            let location = split.config().location().to_owned();
            if let Some(password) = &inline {
                self.sources.redactor.register(password.expose());
            }
            let credential = match (inline, credential) {
                (Some(_), Some(_)) => {
                    return Err(invalid(format!(
                        "postgres source {name} has a password in its URL and a credential; \
                         give one of them"
                    )));
                }
                (Some(password), None) => Credential::Password(password),
                (None, None) => Credential::None,
                (None, Some(SourceCredential::Env { name })) => {
                    Credential::Reference(SecretRef::Env { name })
                }
                (None, Some(SourceCredential::File { path })) => {
                    Credential::Reference(SecretRef::File {
                        path: PathBuf::from(path),
                    })
                }
                (None, Some(SourceCredential::Password { value })) => {
                    if value.is_empty() {
                        return Err(invalid(format!(
                            "the password credential of postgres source {name} is empty"
                        )));
                    }
                    self.sources.redactor.register(&value);
                    Credential::Password(Secret::new(value))
                }
            };
            return Ok(Registration {
                name,
                kind,
                location,
                credential,
            });
        }
        if credential.is_some() {
            return Err(invalid(format!("{kind} source {name} takes no credential")));
        }
        // The location is not echoed: a client may have sent a URL with a
        // password for a kind that reads a path.
        if !Path::new(&location).is_absolute() {
            return Err(invalid(format!(
                "the location of {kind} source {name} must be an absolute path"
            )));
        }
        Ok(Registration {
            name,
            kind,
            location,
            credential: Credential::None,
        })
    }

    /// Removes the source `source_id` under the idempotency key `key`, then
    /// deletes the secret the daemon stored for it and its graph file.
    pub async fn remove_source(
        &self,
        source_id: &str,
        key: &IdempotencyKey,
    ) -> Result<RemoveSourceResponse, ErrorBody> {
        let id = parse_source_id(source_id)?;
        let fingerprint = fingerprint("remove_source", json!({ "source_id": id.as_str() }));
        let key = key.as_str().to_owned();
        let guard = self.sources.lock(&id).await;
        let removing = id.clone();
        let written = self
            .blocking(move |store| {
                store
                    .remove_source_keyed(&removing, &key, &fingerprint, |committed| {
                        render(&RemoveSourceResponse {
                            source: protocol_source(&committed.record),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        if let KeyedWrite::Applied { committed, .. } = &written {
            let source = &committed.record;
            if let Some(reference @ SecretRef::Stored { .. }) = reference(source) {
                self.forget_secret(reference).await;
            }
            let path = self.sources.graph_path(&source.id);
            let deleted = off_thread(move || {
                for file in graph_files(&path) {
                    remove(&file).map_err(|error| internal(error.to_string()))?;
                }
                Ok(())
            })
            .await;
            if let Err(error) = deleted {
                tracing::warn!(
                    source_id = %source.id,
                    error = %error.message,
                    "the graph file of a removed source was not deleted"
                );
            }
            tracing::info!(
                source_id = %source.id,
                workspace_id = %source.workspace_id,
                name = %source.name,
                kind = source.kind.as_str(),
                location = %source.location,
                "source removed"
            );
        }
        drop(guard);
        if matches!(written, KeyedWrite::Applied { .. }) {
            self.sources.forget(&id);
        }
        self.answer(&written)
    }

    /// Discovers the source `source_id` under the idempotency key `key`; see
    /// "Graphs" in the module documentation.
    pub async fn discover_source(
        &self,
        source_id: &str,
        key: &IdempotencyKey,
        request: DiscoverSourceRequest,
    ) -> Result<DiscoverSourceResponse, ErrorBody> {
        let id = parse_source_id(source_id)?;
        let fingerprint = fingerprint(
            "discover_source",
            json!({ "source_id": id.as_str(), "body": to_value(&request)? }),
        );
        let key = key.as_str().to_owned();
        let _guard = self.sources.lock(&id).await;
        if let Some(response) = self.replayed(&key, &fingerprint).await? {
            return Ok(response);
        }
        let reading = id.clone();
        let source = self
            .blocking(move |store| store.source(&reading).map_err(store_error))
            .await?;

        let target = Target::of(&source);
        let credential = reference(&source);
        let secrets = self.sources.secrets.clone();
        let graphs_dir = self.sources.graphs_dir.clone();
        let state_dir = self.sources.state_dir.clone();
        let path = self.sources.graph_path(&source.id);
        let discovered = off_thread(move || {
            let secret = credential
                .map(|reference| secrets.resolve(&reference).map_err(secret_error))
                .transpose()?;
            let configs = target.configs(secret, &state_dir)?;
            let stems = Target::stems(&configs);
            let name = target.name.clone();
            let failed = |cause: &dyn fmt::Display| discovery_failed(&name, cause);
            target.with_connection(configs, |connection| {
                let metadata = connection.discover().map_err(|error| failed(&error))?;
                let tables = ordered_tables(&metadata, &stems);
                state_dir::create_private_dir(&graphs_dir)
                    .and_then(|()| state_dir::create_private_file(&path).map(drop))
                    .map_err(|error| failed(&error))?;
                let mut graph =
                    GraphStore::create_or_open(&path).map_err(|error| failed(&error))?;
                let outcome = graph
                    .record_discovery(
                        connection,
                        tables,
                        &QueryOptions::default(),
                        &ProfileOptions::default(),
                        SystemTime::now(),
                    )
                    .map_err(|error| failed(&error))?;
                let revision = outcome.revision.number;
                let nodes = graph.nodes_at(revision).map_err(|error| failed(&error))?;
                let count = |kind| nodes.iter().filter(|node| node.kind == kind).count() as u64;
                Ok(SourceDiscovery {
                    revision,
                    tables: count(NodeKind::Table),
                    relationships: count(NodeKind::Relationship),
                })
            })
        })
        .await;
        let discovery = match discovered {
            Ok(discovery) => discovery,
            Err(refusal) => {
                tracing::info!(
                    source_id = %source.id,
                    workspace_id = %source.workspace_id,
                    name = %source.name,
                    kind = source.kind.as_str(),
                    location = %source.location,
                    code = refusal.code.as_str(),
                    "source discovery failed"
                );
                return Err(refusal);
            }
        };

        let written = self
            .blocking(move |store| {
                store
                    .record_source_discovery_keyed(
                        &id,
                        discovery,
                        &key,
                        &fingerprint,
                        |committed| {
                            render(&DiscoverSourceResponse {
                                source_id: committed.record.id.as_str().to_owned(),
                                revision: discovery.revision,
                                tables: discovery.tables,
                                relationships: discovery.relationships,
                                seq: event_seq(committed)?,
                            })
                        },
                    )
                    .map_err(store_error)
            })
            .await?;
        tracing::info!(
            source_id = %source.id,
            workspace_id = %source.workspace_id,
            name = %source.name,
            kind = source.kind.as_str(),
            location = %source.location,
            revision = discovery.revision,
            tables = discovery.tables,
            relationships = discovery.relationships,
            "source discovered"
        );
        self.answer(&written)
    }

    /// The response a keyed write stored under `key` for the request
    /// `fingerprint`, or `None` when no write stored the key; an operation
    /// looks it up before it does work outside the store.
    async fn replayed<R: DeserializeOwned>(
        &self,
        key: &str,
        fingerprint: &str,
    ) -> Result<Option<R>, ErrorBody> {
        let (key, fingerprint) = (key.to_owned(), fingerprint.to_owned());
        self.blocking(move |store| {
            store
                .keyed_response(&key, &fingerprint)
                .map_err(store_error)
        })
        .await?
        .map(|response| parse_response(&response))
        .transpose()
    }

    /// Deletes the stored secret `reference` names, logging a failure: the
    /// change it belonged to is already settled.
    async fn forget_secret(&self, reference: SecretRef) {
        let secrets = self.sources.secrets.clone();
        let deleted = off_thread(move || {
            secrets
                .delete(&reference)
                .map_err(|error| internal(error.to_string()))
        })
        .await;
        if let Err(error) = deleted {
            tracing::warn!(error = %error.message, "a stored source secret was not deleted");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// A fresh directory for the test `name`, under the `tmp` directory of
    /// the target directory (the test binary is
    /// `<target>/<profile>/deps/<binary>` or one level deeper with a target
    /// triple), unique to this process.
    fn scratch(name: &str) -> PathBuf {
        let binary = std::env::current_exe().unwrap();
        let target = binary.ancestors().nth(3).unwrap();
        let dir = target
            .join("tmp/noetaxis-daemon-sources-unit")
            .join(format!("{name}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A state directory with a store file and a graph directory, in a
    /// fresh scratch directory, and that scratch directory.
    fn state_dir(name: &str) -> (PathBuf, PathBuf) {
        let dir = scratch(name);
        let state = dir.join("state");
        fs::create_dir_all(state.join(GRAPHS_DIR)).unwrap();
        fs::write(state.join("store.sqlite3"), "store").unwrap();
        (dir, state)
    }

    #[test]
    fn the_state_directory_and_every_path_under_it_resolve_into_it() {
        let (dir, state) = state_dir("contained-inside");
        assert!(resolves_into(&state, &state));
        assert!(resolves_into(&state, &state.join("store.sqlite3")));
        assert!(resolves_into(&state, &state.join(GRAPHS_DIR)));
        // A `..` counts by where it leads.
        let around = dir.join("elsewhere/../state/store.sqlite3");
        fs::create_dir(dir.join("elsewhere")).unwrap();
        assert!(resolves_into(&state, &around));
        // So does a link that lives outside, to a file or to the directory.
        symlink(state.join("store.sqlite3"), dir.join("link.sqlite3")).unwrap();
        assert!(resolves_into(&state, &dir.join("link.sqlite3")));
        symlink(&state, dir.join("state-link")).unwrap();
        assert!(resolves_into(&state, &dir.join("state-link")));
        // And a state directory named through a link holds the same paths.
        assert!(resolves_into(
            &dir.join("state-link"),
            &state.join("store.sqlite3")
        ));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_path_outside_a_sibling_with_a_common_prefix_and_a_missing_path_do_not_resolve_into_it() {
        let (dir, state) = state_dir("contained-outside");
        fs::write(dir.join("data.csv"), "a\n1\n").unwrap();
        assert!(!resolves_into(&state, &dir.join("data.csv")));
        assert!(!resolves_into(&state, &dir));
        // A sibling whose name starts with the state directory's name.
        let sibling = dir.join("state-other");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("store.sqlite3"), "other").unwrap();
        assert!(!resolves_into(&state, &sibling));
        assert!(!resolves_into(&state, &sibling.join("store.sqlite3")));
        // A link from inside the state directory to a file outside counts
        // by its target.
        symlink(dir.join("data.csv"), state.join("out.csv")).unwrap();
        assert!(!resolves_into(&state, &state.join("out.csv")));
        // A path that does not exist resolves nowhere, inside or outside.
        assert!(!resolves_into(&state, &dir.join("missing.db")));
        assert!(!resolves_into(&state, &state.join("missing.db")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_directory_source_reaches_the_state_directory_through_a_data_file_link() {
        let (dir, state) = state_dir("contained-data-file");
        fs::write(state.join("planted.csv"), "a\n1\n").unwrap();
        let data = dir.join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("plain.csv"), "a\n1\n").unwrap();
        let target = |kind, location: &Path| Target {
            name: "probe".to_owned(),
            kind,
            location: location.to_str().unwrap().to_owned(),
        };
        assert!(!target(SourceKind::Csv, &data).reaches_state_dir(&state));
        symlink(state.join("planted.csv"), data.join("peek.csv")).unwrap();
        assert!(target(SourceKind::Csv, &data).reaches_state_dir(&state));
        // A kind whose files the directory does not hold reads none of them.
        assert!(!target(SourceKind::Parquet, &data).reaches_state_dir(&state));
        let refusal = target(SourceKind::Csv, &data)
            .configs(None, &state)
            .unwrap_err();
        assert_eq!(refusal.code, ErrorCode::SourceUnavailable);
        assert!(refusal.message.contains("state directory"), "{refusal:?}");
        // A PostgreSQL URL is no path.
        let url = Path::new("postgres://reader@db/shop");
        assert!(!target(SourceKind::Postgres, url).reaches_state_dir(&state));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn graph_files_and_their_sidecars_name_their_source() {
        let id = SourceId::mint().unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let name = format!("{id}.sqlite3{suffix}");
            assert_eq!(graph_source(&name), Some(id.as_str()), "{name}");
        }
        for name in [
            "notes.txt",
            "src_nope.sqlite3",
            &format!("{id}.sqlite3-journal"),
            &format!("{id}.db"),
        ] {
            assert_eq!(graph_source(name), None, "{name}");
        }
    }

    #[test]
    fn item_ids_are_fresh_and_valid() {
        let one = new_item_id().unwrap();
        let two = new_item_id().unwrap();
        assert_ne!(one, two);
        for item_id in [&one, &two] {
            assert!(item_id.starts_with(ITEM_PREFIX), "{item_id}");
            check_item_id(item_id).unwrap();
        }
    }

    #[test]
    fn an_unsupported_kind_is_named_only_when_it_is_a_plain_word() {
        assert_eq!(parse_kind("csv").unwrap(), SourceKind::Csv);
        let named = parse_kind("mysql").unwrap_err();
        assert_eq!(named.code, ErrorCode::UnsupportedSourceKind);
        assert!(named.message.contains("`mysql`"), "{}", named.message);
        let hidden = parse_kind("postgres://u:s3cr3t@h/db").unwrap_err();
        assert_eq!(hidden.code, ErrorCode::UnsupportedSourceKind);
        assert!(!hidden.message.contains("s3cr3t"), "{}", hidden.message);
    }

    #[test]
    fn stored_references_lose_their_item_id_on_the_wire() {
        let reference = SecretRef::Stored {
            backend: BackendKind::File,
            item_id: "pw_1".to_owned(),
        };
        let source = store::Source {
            id: SourceId::mint().unwrap(),
            workspace_id: crate::id::WorkspaceId::mint().unwrap(),
            name: "ledger".to_owned(),
            kind: SourceKind::Postgres,
            location: "postgres://reader@db:5432/ledger?sslmode=verify-full".to_owned(),
            credential: Some(serde_json::to_value(&reference).unwrap()),
            created_at: 1,
            updated_at: 1,
        };
        assert_eq!(
            protocol_source(&source).credential,
            Some(CredentialRef::Stored {
                backend: "file".to_owned()
            })
        );
        assert_eq!(super::reference(&source), Some(reference));
        let odd = store::Source {
            credential: Some(json!({"vault": "x"})),
            ..source
        };
        assert_eq!(
            protocol_source(&odd).credential,
            Some(CredentialRef::Unknown)
        );
        assert_eq!(super::reference(&odd), None);
    }
}
