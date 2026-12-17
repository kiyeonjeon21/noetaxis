//! The numbered schema steps of the store.
//!
//! A step is never edited once released: a change to the schema is a new
//! step with the next version.

/// One numbered step of the store's schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// The schema version the step brings the store to.
    pub version: u32,
    /// The statements of the step.
    pub sql: &'static str,
}

/// The steps, in order, numbered from 1 without a gap; the last one's
/// version is [`SCHEMA_VERSION`].
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: MIGRATION_1,
    },
    Migration {
        version: 2,
        sql: MIGRATION_2,
    },
    Migration {
        version: 3,
        sql: MIGRATION_3,
    },
];

/// The schema version this binary writes and the newest it opens.
pub const SCHEMA_VERSION: u32 = MIGRATIONS[MIGRATIONS.len() - 1].version;

/// Version 1: the migration record, the ID ledger and every entity table.
///
/// - `schema_migrations`: one row per applied step, with when it was applied
///   in Unix milliseconds.
/// - `minted_ids`: every ID the daemon minted, with its kind prefix; rows are
///   never changed or deleted, so a deleted entity's ID is never minted
///   again, and every entity's `id` references it.
/// - `workspaces`, with `last_seq`, the sequence number of its latest event.
/// - `sessions`, open or closed; a closed session stays recorded with when it
///   closed, and a session never changes workspace.
/// - `blocks`, with a type fixed at creation, a lifecycle state, a version and
///   their configuration as JSON; their source and artifact references are
///   plain IDs without foreign keys, so a block can outlive what it points to.
/// - `sources`, `queries` with their execution state, and `artifacts`, the
///   files of which live outside the database.
/// - `events`: one per state transition, numbered per workspace by `seq`,
///   never changed.
/// - `devices` and `enrollment_tokens`.
///
/// Times are Unix milliseconds.
const MIGRATION_1: &str = "
CREATE TABLE schema_migrations (
    version INTEGER PRIMARY KEY CHECK (version >= 1),
    applied_at INTEGER NOT NULL
) STRICT;

CREATE TABLE minted_ids (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL
        CHECK (kind IN ('ws', 'ses', 'blk', 'evt', 'src', 'qry', 'art', 'dev', 'enr')),
    minted_at INTEGER NOT NULL,
    CHECK (substr(id, 1, length(kind) + 1) = kind || '_')
) STRICT;
CREATE TRIGGER minted_ids_are_not_changed BEFORE UPDATE ON minted_ids
BEGIN
    SELECT RAISE(ABORT, 'minted IDs are never changed');
END;
CREATE TRIGGER minted_ids_are_not_deleted BEFORE DELETE ON minted_ids
BEGIN
    SELECT RAISE(ABORT, 'minted IDs are never deleted, so no ID is minted twice');
END;

CREATE TABLE workspaces (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_seq INTEGER NOT NULL DEFAULT 0 CHECK (last_seq >= 0)
) STRICT;

CREATE TABLE sessions (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    state TEXT NOT NULL CHECK (state IN ('open', 'closed')),
    created_at INTEGER NOT NULL,
    closed_at INTEGER,
    CHECK ((state = 'open') = (closed_at IS NULL))
) STRICT;
CREATE INDEX sessions_by_workspace ON sessions (workspace_id, created_at);
CREATE TRIGGER sessions_keep_their_workspace BEFORE UPDATE OF workspace_id ON sessions
WHEN NEW.workspace_id IS NOT OLD.workspace_id
BEGIN
    SELECT RAISE(ABORT, 'a session belongs to one workspace for its whole life');
END;

CREATE TABLE blocks (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    session_id TEXT NOT NULL REFERENCES sessions (id),
    block_type TEXT NOT NULL CHECK (block_type IN ('sql', 'table')),
    lifecycle TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version >= 1),
    config TEXT NOT NULL,
    source_id TEXT,
    artifact_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX blocks_by_workspace ON blocks (workspace_id, created_at);
CREATE TRIGGER blocks_keep_their_type BEFORE UPDATE OF block_type ON blocks
WHEN NEW.block_type IS NOT OLD.block_type
BEGIN
    SELECT RAISE(ABORT, 'a block type is fixed at creation');
END;

CREATE TABLE sources (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    config TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE queries (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    session_id TEXT NOT NULL REFERENCES sessions (id),
    block_id TEXT REFERENCES blocks (id),
    source_id TEXT,
    statement TEXT NOT NULL,
    execution_state TEXT NOT NULL CHECK (execution_state IN
        ('queued', 'running', 'completed', 'failed', 'cancelled', 'interrupted')),
    error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE artifacts (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    query_id TEXT REFERENCES queries (id),
    format TEXT NOT NULL,
    relative_path TEXT NOT NULL,
    byte_size INTEGER,
    row_count INTEGER,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE events (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    seq INTEGER NOT NULL CHECK (seq >= 1),
    kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    payload TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    UNIQUE (workspace_id, seq)
) STRICT;
CREATE TRIGGER events_are_not_changed BEFORE UPDATE ON events
BEGIN
    SELECT RAISE(ABORT, 'events are never changed');
END;

CREATE TABLE devices (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    name TEXT NOT NULL,
    enrolled_at INTEGER NOT NULL,
    revoked_at INTEGER
) STRICT;

CREATE TABLE enrollment_tokens (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    token_hash BLOB NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at INTEGER,
    device_id TEXT REFERENCES devices (id)
) STRICT;
";

/// Version 2: the idempotency keys of keyed writes.
///
/// - `idempotency_keys`: one row per key a keyed write committed, with the
///   fingerprint of the request it came with, the response it returned as
///   opaque JSON text, and the workspace and sequence position it belongs
///   to: the sequence number of the event it recorded, or the workspace's
///   latest sequence number when it changed nothing.
///   A row is never changed; it is deleted together with the events of its
///   workspace up to its position when event retention prunes them.
///
/// Times are Unix milliseconds.
const MIGRATION_2: &str = "
CREATE TABLE idempotency_keys (
    key TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    response TEXT NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    seq INTEGER NOT NULL CHECK (seq >= 1),
    created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX idempotency_keys_by_position ON idempotency_keys (workspace_id, seq);
CREATE TRIGGER idempotency_keys_are_not_changed BEFORE UPDATE ON idempotency_keys
BEGIN
    SELECT RAISE(ABORT, 'idempotency keys are never changed');
END;
";

/// Version 3: the sources of a workspace.
///
/// - `sources` is replaced. The table of step 1 had no workspace and no
///   release ever wrote a row to it, so it is dropped rather than carried.
///   A source belongs to one workspace for its whole life, its `name` is
///   unique within that workspace, its `kind` is one of the six source
///   kinds, and `location` is where it is read from, without any password.
///   `credential` is `NULL` or the JSON text of a reference to the secret
///   the source connects with, never the secret itself.
///   A removed source's row is deleted; its ID stays in `minted_ids`.
///
/// Times are Unix milliseconds.
const MIGRATION_3: &str = "
DROP TABLE sources;
CREATE TABLE sources (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    kind TEXT NOT NULL
        CHECK (kind IN ('sqlite', 'duckdb', 'csv', 'parquet', 'json', 'postgres')),
    location TEXT NOT NULL,
    credential TEXT CHECK (credential IS NULL OR json_valid(credential)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (workspace_id, name)
) STRICT;
CREATE INDEX sources_by_workspace ON sources (workspace_id, created_at);
CREATE TRIGGER sources_keep_their_workspace BEFORE UPDATE OF workspace_id ON sources
WHEN NEW.workspace_id IS NOT OLD.workspace_id
BEGIN
    SELECT RAISE(ABORT, 'a source belongs to one workspace for its whole life');
END;
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_numbered_from_one_without_a_gap() {
        for (index, step) in MIGRATIONS.iter().enumerate() {
            assert_eq!(usize::try_from(step.version).unwrap(), index + 1);
        }
        assert_eq!(usize::try_from(SCHEMA_VERSION).unwrap(), MIGRATIONS.len());
    }
}
