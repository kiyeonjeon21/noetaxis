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
    Migration {
        version: 4,
        sql: MIGRATION_4,
    },
    Migration {
        version: 5,
        sql: MIGRATION_5,
    },
    Migration {
        version: 6,
        sql: MIGRATION_6,
    },
    Migration {
        version: 7,
        sql: MIGRATION_7,
    },
    Migration {
        version: 8,
        sql: MIGRATION_8,
    },
    Migration {
        version: 9,
        sql: MIGRATION_9,
    },
    Migration {
        version: 10,
        sql: MIGRATION_10,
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

/// Version 4: the queries and artifacts of a workspace.
///
/// - `artifacts` and `queries` are replaced. The tables of step 1 lacked
///   what a query and an artifact record need, and no release ever wrote a
///   row to them, so they are dropped rather than carried, `artifacts` first
///   since it references `queries`.
/// - `queries`: one row per execution of an SQL block, in the workspace and
///   session of its block, with the statement, source, `route` (the engine
///   name) and limits copied from the block when it was queued, its
///   `execution_state`, its `error` as the JSON object `{code, message}` or
///   `NULL`, the `artifact_id` and `table_block_id` a completed query
///   produced, kept after the artifact is deleted, and when it was queued,
///   `started_at` when it started running and `finished_at` when it reached
///   a terminal state.
///   Rows are never deleted; the state moves only as the transition table
///   of the store's query writes allows.
/// - `artifacts`: one row per artifact a query completed with, at most one
///   per query, with the Table block that shows it, the `content_type` and
///   the `relative_path` of its file under the state directory (unique),
///   its `schema` as JSON, `row_count`, `byte_size`, `batch_rows` (the row
///   count of each record batch, a JSON array), whether it is `truncated`,
///   its `retention` policy, its `provenance` as JSON without any
///   credential, and its `execution` metadata as JSON.
///   A deleted artifact's row is deleted; its ID stays in `minted_ids`.
///
/// Times are Unix milliseconds.
const MIGRATION_4: &str = "
DROP TABLE artifacts;
DROP TABLE queries;

CREATE TABLE queries (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    session_id TEXT NOT NULL REFERENCES sessions (id),
    block_id TEXT NOT NULL REFERENCES blocks (id),
    source_id TEXT,
    statement TEXT NOT NULL,
    route TEXT CHECK (route IS NULL OR route IN ('sqlite', 'duckdb', 'postgres')),
    max_rows INTEGER CHECK (max_rows IS NULL OR max_rows >= 0),
    statement_timeout_ms INTEGER
        CHECK (statement_timeout_ms IS NULL OR statement_timeout_ms >= 0),
    execution_state TEXT NOT NULL CHECK (execution_state IN
        ('queued', 'running', 'completed', 'failed', 'cancelled', 'interrupted')),
    error TEXT CHECK (error IS NULL OR (json_valid(error)
        AND json_type(error, '$.code') IS 'text'
        AND json_type(error, '$.message') IS 'text')),
    artifact_id TEXT,
    table_block_id TEXT,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX queries_by_workspace ON queries (workspace_id, created_at);
CREATE INDEX queries_by_execution_state ON queries (execution_state);
CREATE TRIGGER queries_keep_their_workspace BEFORE UPDATE OF workspace_id ON queries
WHEN NEW.workspace_id IS NOT OLD.workspace_id
BEGIN
    SELECT RAISE(ABORT, 'a query belongs to one workspace for its whole life');
END;

CREATE TABLE artifacts (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    query_id TEXT NOT NULL UNIQUE REFERENCES queries (id),
    block_id TEXT NOT NULL REFERENCES blocks (id),
    content_type TEXT NOT NULL CHECK (length(content_type) > 0),
    relative_path TEXT NOT NULL UNIQUE CHECK (length(relative_path) > 0),
    schema TEXT NOT NULL CHECK (json_valid(schema)),
    row_count INTEGER NOT NULL CHECK (row_count >= 0),
    byte_size INTEGER NOT NULL CHECK (byte_size >= 0),
    batch_rows TEXT NOT NULL CHECK (json_valid(batch_rows) AND json_type(batch_rows) IS 'array'),
    truncated INTEGER NOT NULL CHECK (truncated IN (0, 1)),
    retention TEXT NOT NULL CHECK (length(retention) > 0),
    provenance TEXT NOT NULL CHECK (json_valid(provenance)),
    execution TEXT NOT NULL CHECK (json_valid(execution)),
    created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX artifacts_by_workspace ON artifacts (workspace_id, created_at);
CREATE TRIGGER artifacts_are_not_changed BEFORE UPDATE ON artifacts
BEGIN
    SELECT RAISE(ABORT, 'artifacts are never changed; a deleted artifact is removed');
END;
";

/// Version 5: the secret hash of an enrolled device.
///
/// - `devices` gains `secret_hash`, the SHA-256 digest of the device's
///   secret, never the secret.
///   No release before this step wrote a device, so the table is empty in
///   every version 4 store, but SQLite adds no `NOT NULL` column without a
///   default.
///   The column is therefore nullable, and a stored value is a 32-byte BLOB;
///   a row without one can never authenticate, since verification compares
///   a presented secret's digest only with a stored digest of 32 bytes and
///   refuses every other row as it refuses a wrong secret.
///   The store writes every device with its digest.
/// - A device's digest is never changed, and a revoked device stays revoked
///   at the time of its first revoke.
const MIGRATION_5: &str = "
ALTER TABLE devices ADD COLUMN secret_hash BLOB
    CHECK (secret_hash IS NULL OR (typeof(secret_hash) = 'blob' AND length(secret_hash) = 32));
CREATE TRIGGER devices_keep_their_secret_hash BEFORE UPDATE OF secret_hash ON devices
WHEN NEW.secret_hash IS NOT OLD.secret_hash
BEGIN
    SELECT RAISE(ABORT, 'a device keeps the secret hash it enrolled with');
END;
CREATE TRIGGER devices_stay_revoked BEFORE UPDATE OF revoked_at ON devices
WHEN OLD.revoked_at IS NOT NULL AND NEW.revoked_at IS NOT OLD.revoked_at
BEGIN
    SELECT RAISE(ABORT, 'a revoked device stays revoked from its first revoke');
END;
";

/// Version 6: the attribution of an agent query and of its artifact.
///
/// - `queries` gains `attribution`, the JSON object the daemon records for
///   a query of an agent request: who asked for it, by the principal the
///   daemon authenticated, in which workspace and session, and the client
///   label the request reported, marked as reported by the client.
///   It is `NULL` for every other query, and for every query of an earlier
///   version, which had no agent request; it never holds a statement, a row
///   or a credential.
///   A query keeps the attribution it was queued with.
/// - `artifacts` gains `attribution`, the attribution of the query that
///   produced the artifact, copied when the artifact is recorded; an
///   artifact is never changed, so neither is its copy.
const MIGRATION_6: &str = "
ALTER TABLE queries ADD COLUMN attribution TEXT
    CHECK (attribution IS NULL OR (json_valid(attribution) AND json_type(attribution) IS 'object'));
CREATE TRIGGER queries_keep_their_attribution BEFORE UPDATE OF attribution ON queries
WHEN NEW.attribution IS NOT OLD.attribution
BEGIN
    SELECT RAISE(ABORT, 'a query keeps the attribution it was queued with');
END;
ALTER TABLE artifacts ADD COLUMN attribution TEXT
    CHECK (attribution IS NULL OR (json_valid(attribution) AND json_type(attribution) IS 'object'));
";

/// Version 7: the query policy of a workspace's agent queries.
///
/// - `workspace_query_policies`: at most one row per workspace, the policy
///   an administrator set for its agent queries: the most rows and bytes
///   the artifact of one agent query keeps, the statement timeout in
///   milliseconds, each at least 1, and `allowed_source_ids`, `NULL` for
///   every source of the workspace or a JSON array of source IDs, with when
///   it was last set.
///   A workspace without a row runs under the daemon's default policy, so
///   every store of an earlier version keeps its behavior; resetting a
///   policy deletes its row.
///   The row holds no statement, no row and no credential.
///
/// Times are Unix milliseconds.
const MIGRATION_7: &str = "
CREATE TABLE workspace_query_policies (
    workspace_id TEXT PRIMARY KEY REFERENCES workspaces (id),
    max_rows INTEGER NOT NULL CHECK (max_rows >= 1),
    max_result_bytes INTEGER NOT NULL CHECK (max_result_bytes >= 1),
    statement_timeout_ms INTEGER NOT NULL CHECK (statement_timeout_ms >= 1),
    allowed_source_ids TEXT CHECK (allowed_source_ids IS NULL
        OR (json_valid(allowed_source_ids) AND json_type(allowed_source_ids) IS 'array')),
    updated_at INTEGER NOT NULL
) STRICT;
";

/// Version 8: approvals, the approval policy of a workspace and the
/// terminal input grant of a device.
///
/// - `approvals`: one row per approval, a request that waits for a person's
///   decision, in the workspace and session it was requested in, with the
///   block it belongs to or `NULL`, who asked for it (`requester`, the JSON
///   object of an attribution), what it asks (`action`, a JSON object whose
///   `kind` is also kept as `action_kind`), its `state`, `pending`, then
///   `approved` or `denied`, who or what decided it (`decided_by`, a JSON
///   object with a `kind`, or `NULL` while it is pending), when it was
///   requested, when its timeout denies it (`expires_at`) and when it was
///   decided (`decided_at`, `NULL` while it is pending).
///   A timeout never approves: an approved row's decider is never the
///   timeout.
///   Rows are never deleted, a settled row is never changed, and a pending
///   row changes only its `state`, `decided_by` and `decided_at`, together.
///   Approval IDs are not recorded in `minted_ids`: the check of its `kind`
///   column, from step 1, cannot be widened in a migration, since rebuilding
///   that table fails the foreign keys of every table that references it,
///   even with `defer_foreign_keys`.
///   The `approvals` table is their ledger instead: its rows are never
///   deleted, so an `apr_` ID is never minted twice, and a mint that draws
///   an ID it holds is drawn again.
/// - `workspace_approval_policies`: at most one row per workspace, the
///   approval settings an administrator set: the timeout in milliseconds,
///   at least 1, and `claude_code_allowed_tools`, a JSON array of the
///   Claude Code tools whose permission requests are allowed without an
///   approval, with when it was last set.
///   A workspace without a row runs under the daemon's defaults; resetting
///   its settings deletes its row.
/// - `devices` gains `terminal_input_granted_at`, when an administrator
///   granted the device remote terminal input, or `NULL` for no grant, as
///   for every device of an earlier version.
///
/// Times are Unix milliseconds.
const MIGRATION_8: &str = "
CREATE TABLE approvals (
    id TEXT PRIMARY KEY CHECK (substr(id, 1, 4) = 'apr_' AND length(id) = 30),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    session_id TEXT NOT NULL REFERENCES sessions (id),
    requester TEXT NOT NULL
        CHECK (json_valid(requester) AND json_type(requester) IS 'object'),
    block_id TEXT REFERENCES blocks (id),
    action_kind TEXT NOT NULL CHECK (length(action_kind) > 0),
    action TEXT NOT NULL CHECK (json_valid(action) AND json_type(action) IS 'object'
        AND json_type(action, '$.kind') IS 'text'
        AND json_extract(action, '$.kind') IS action_kind),
    state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'denied')),
    decided_by TEXT CHECK (decided_by IS NULL OR (json_valid(decided_by)
        AND json_type(decided_by) IS 'object'
        AND json_type(decided_by, '$.kind') IS 'text')),
    requested_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK (expires_at > requested_at),
    decided_at INTEGER,
    CHECK ((state = 'pending') = (decided_by IS NULL)),
    CHECK ((state = 'pending') = (decided_at IS NULL)),
    CHECK (NOT (state = 'approved' AND json_extract(decided_by, '$.kind') IS 'timeout'))
) STRICT;
CREATE INDEX approvals_by_workspace ON approvals (workspace_id, requested_at);
CREATE INDEX approvals_pending_by_expiry ON approvals (expires_at) WHERE state = 'pending';
CREATE TRIGGER approvals_are_not_deleted BEFORE DELETE ON approvals
BEGIN
    SELECT RAISE(ABORT, 'approvals are never deleted, so no approval ID is minted twice');
END;
CREATE TRIGGER settled_approvals_are_not_changed BEFORE UPDATE ON approvals
WHEN OLD.state <> 'pending'
BEGIN
    SELECT RAISE(ABORT, 'a settled approval is never changed');
END;
CREATE TRIGGER approvals_keep_their_request BEFORE UPDATE ON approvals
WHEN NEW.id IS NOT OLD.id
    OR NEW.workspace_id IS NOT OLD.workspace_id
    OR NEW.session_id IS NOT OLD.session_id
    OR NEW.requester IS NOT OLD.requester
    OR NEW.block_id IS NOT OLD.block_id
    OR NEW.action_kind IS NOT OLD.action_kind
    OR NEW.action IS NOT OLD.action
    OR NEW.requested_at IS NOT OLD.requested_at
    OR NEW.expires_at IS NOT OLD.expires_at
BEGIN
    SELECT RAISE(ABORT, 'an approval keeps what was requested; only its decision is recorded');
END;

CREATE TABLE workspace_approval_policies (
    workspace_id TEXT PRIMARY KEY REFERENCES workspaces (id),
    timeout_ms INTEGER NOT NULL CHECK (timeout_ms >= 1),
    claude_code_allowed_tools TEXT NOT NULL CHECK (json_valid(claude_code_allowed_tools)
        AND json_type(claude_code_allowed_tools) IS 'array'),
    updated_at INTEGER NOT NULL
) STRICT;

ALTER TABLE devices ADD COLUMN terminal_input_granted_at INTEGER;
";

/// Version 9: the terminal blocks.
///
/// - `terminals`: one row per terminal block, a process on a
///   pseudo-terminal that the daemon runs, in the workspace and session it
///   was created in.
///   Its `id` is a block ID, minted into `minted_ids` with the kind `blk`.
///   The block lives in this table and not in `blocks`: the check of the
///   `block_type` column of `blocks`, from step 1, admits only `sql` and
///   `table` and cannot be widened in a migration, since rebuilding that
///   table fails the foreign keys of `queries`, `artifacts` and `approvals`,
///   which reference it, as rebuilding `minted_ids` does (see step 8).
///   A row holds the block's `lifecycle`, always equal to the terminal's
///   `state`, and its `version`, 1 at creation and one more when the state
///   changes; the `command`, its `args` (a JSON array), the absolute
///   `working_directory` and `env_names`, the JSON array of the names of the
///   environment variables the process was given, never their values; the
///   size in `size_rows` and `size_cols`; `scrollback_max_bytes`, the most
///   bytes of history the terminal keeps; its `state`, `running`, then
///   `exited` or `interrupted`; how the process ended, by `exit_code` or by
///   `exit_signal`, at most one of them; the `exit_reason`
///   (`process_exited` for `exited`, `daemon_shutdown` or `daemon_restart`
///   for `interrupted`); `final_output_offset`, how many bytes the process
///   wrote when the terminal left `running`; and when it was created, last
///   changed and ended (`ended_at`).
///   While it runs, every exit field, `final_output_offset` and `ended_at`
///   are `NULL`; once it left `running`, the reason, the final offset and
///   `ended_at` are set, an `exited` terminal has an exit code or signal,
///   and a `daemon_restart` has neither, since the daemon did not see the
///   process end.
///   A row keeps its workspace, its session and what it runs for its whole
///   life, and a row that left `running` is never changed again.
///
/// Times are Unix milliseconds.
const MIGRATION_9: &str = "
CREATE TABLE terminals (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id) CHECK (substr(id, 1, 4) = 'blk_'),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    session_id TEXT NOT NULL REFERENCES sessions (id),
    lifecycle TEXT NOT NULL CHECK (lifecycle = state),
    version INTEGER NOT NULL CHECK (version >= 1),
    command TEXT NOT NULL CHECK (length(command) > 0),
    args TEXT NOT NULL CHECK (json_valid(args) AND json_type(args) IS 'array'),
    working_directory TEXT NOT NULL CHECK (substr(working_directory, 1, 1) = '/'),
    env_names TEXT NOT NULL CHECK (json_valid(env_names) AND json_type(env_names) IS 'array'),
    size_rows INTEGER NOT NULL CHECK (size_rows BETWEEN 1 AND 65535),
    size_cols INTEGER NOT NULL CHECK (size_cols BETWEEN 1 AND 65535),
    scrollback_max_bytes INTEGER NOT NULL CHECK (scrollback_max_bytes >= 0),
    state TEXT NOT NULL CHECK (state IN ('running', 'exited', 'interrupted')),
    exit_code INTEGER,
    exit_signal INTEGER CHECK (exit_signal IS NULL OR exit_signal >= 1),
    exit_reason TEXT CHECK (exit_reason IS NULL
        OR exit_reason IN ('process_exited', 'daemon_shutdown', 'daemon_restart')),
    final_output_offset INTEGER CHECK (final_output_offset IS NULL OR final_output_offset >= 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    ended_at INTEGER,
    CHECK (exit_code IS NULL OR exit_signal IS NULL),
    CHECK ((state = 'running') = (exit_reason IS NULL)),
    CHECK ((state = 'running') = (final_output_offset IS NULL)),
    CHECK ((state = 'running') = (ended_at IS NULL)),
    CHECK (state <> 'running' OR (exit_code IS NULL AND exit_signal IS NULL)),
    CHECK (state <> 'exited' OR (exit_reason IS 'process_exited'
        AND (exit_code IS NOT NULL OR exit_signal IS NOT NULL))),
    CHECK (state <> 'interrupted' OR exit_reason IN ('daemon_shutdown', 'daemon_restart')),
    CHECK (exit_reason IS NOT 'daemon_restart' OR (exit_code IS NULL AND exit_signal IS NULL))
) STRICT;
CREATE INDEX terminals_by_workspace ON terminals (workspace_id, created_at);
CREATE INDEX terminals_running ON terminals (created_at) WHERE state = 'running';
CREATE TRIGGER terminals_keep_what_they_run BEFORE UPDATE ON terminals
WHEN NEW.id IS NOT OLD.id
    OR NEW.workspace_id IS NOT OLD.workspace_id
    OR NEW.session_id IS NOT OLD.session_id
    OR NEW.command IS NOT OLD.command
    OR NEW.args IS NOT OLD.args
    OR NEW.working_directory IS NOT OLD.working_directory
    OR NEW.env_names IS NOT OLD.env_names
    OR NEW.scrollback_max_bytes IS NOT OLD.scrollback_max_bytes
    OR NEW.created_at IS NOT OLD.created_at
BEGIN
    SELECT RAISE(ABORT, 'a terminal keeps its workspace, its session and what it runs');
END;
CREATE TRIGGER ended_terminals_are_not_changed BEFORE UPDATE ON terminals
WHEN OLD.state <> 'running'
BEGIN
    SELECT RAISE(ABORT, 'a terminal that left running is never changed');
END;
";

/// Version 10: the Agent blocks, their transcripts, the approvals of their
/// tool permissions and the Agent block an agent query came from.
///
/// - `agents`: one row per Agent block, a Claude Code session the daemon
///   runs headless, in the workspace and session it was created in.
///   Its `id` is a block ID, minted into `minted_ids` with the kind `blk`;
///   the block lives in this table and not in `blocks`, for the reason step
///   9 gives for terminals.
///   A row holds the principal that created the block (`creator`, the JSON
///   object of a principal on the wire, such as `{"type": "local_owner"}`),
///   the block's `lifecycle`, always equal to the Agent block's `state`, and
///   its `version`, 1 at creation and one more when the state changes; its
///   `state`, `running`, `idle`, `failed` or `interrupted`, with the
///   `state_reason` it left `running` for (`turn_completed` for `idle`,
///   `process_failed` for `failed`, `daemon_shutdown` or `daemon_restart`
///   for `interrupted`, `NULL` while it runs); the Claude Code session ID
///   the daemon recorded from Claude Code's output, 1 to 1024 bytes, or
///   `NULL`; `last_turn`, the JSON object of the result of its last turn
///   that ended with one, or `NULL`; `transcript_len`, the index of its
///   last transcript item, always the highest `item_index` of its items or
///   0; and when it was created and last changed.
///   A row keeps its workspace, its session, its creator and its creation
///   time for its whole life, and is never deleted.
/// - `agent_transcript_items`: the transcript of each Agent block, one row
///   per item, keyed by the block and the item's `item_index`, 1 for its
///   first item and one more for each next one, with no gap: an item whose
///   index is not its block's `transcript_len` plus one is refused.
///   A row holds the item's `kind`, the `entry`, the JSON object of the
///   transcript entry on the wire, whose `kind` is the column's and whose
///   text is at most 1 MiB, whether a text of the entry was cut to its cap
///   (`truncated`), and when it was recorded.
///   Items are never changed or deleted.
/// - `approvals` is rebuilt with its rows, in their order, so that its
///   `block_id` references the ID ledger instead of `blocks`: an approval of
///   a Claude Code tool permission belongs to an Agent block, which is not a
///   row of `blocks`.
///   Only that reference changes; a block ID is still required to be a
///   minted `blk_` ID, and the indexes and triggers of step 8 are created
///   again as they were.
///   No table references `approvals`, so it can be rebuilt, unlike `blocks`
///   and `minted_ids` (see step 8).
/// - `queries` and `artifacts` gain `origin_block_id`, the Agent block whose
///   MCP server made the agent query, or `NULL` for every other query and
///   for every query of an earlier version; only a query with an
///   attribution, an agent query, can have one.
///   A query keeps the origin it was queued with, and its artifact copies
///   it when it is recorded.
///
/// Times are Unix milliseconds.
const MIGRATION_10: &str = "
CREATE TABLE agents (
    id TEXT PRIMARY KEY REFERENCES minted_ids (id) CHECK (substr(id, 1, 4) = 'blk_'),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    session_id TEXT NOT NULL REFERENCES sessions (id),
    creator TEXT NOT NULL CHECK (json_valid(creator) AND json_type(creator) IS 'object'
        AND json_type(creator, '$.type') IS 'text'),
    lifecycle TEXT NOT NULL CHECK (lifecycle = state),
    version INTEGER NOT NULL CHECK (version >= 1),
    state TEXT NOT NULL CHECK (state IN ('running', 'idle', 'failed', 'interrupted')),
    state_reason TEXT CHECK (state_reason IS NULL OR state_reason IN
        ('turn_completed', 'process_failed', 'daemon_shutdown', 'daemon_restart')),
    claude_code_session_id TEXT CHECK (claude_code_session_id IS NULL
        OR length(CAST(claude_code_session_id AS BLOB)) BETWEEN 1 AND 1024),
    last_turn TEXT CHECK (last_turn IS NULL
        OR (json_valid(last_turn) AND json_type(last_turn) IS 'object')),
    transcript_len INTEGER NOT NULL CHECK (transcript_len >= 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK ((state = 'running') = (state_reason IS NULL)),
    CHECK (state <> 'idle' OR state_reason IS 'turn_completed'),
    CHECK (state <> 'failed' OR state_reason IS 'process_failed'),
    CHECK (state <> 'interrupted' OR state_reason IN ('daemon_shutdown', 'daemon_restart'))
) STRICT;
CREATE INDEX agents_by_workspace ON agents (workspace_id, created_at);
CREATE INDEX agents_running ON agents (created_at) WHERE state = 'running';
CREATE TRIGGER agents_keep_their_identity BEFORE UPDATE ON agents
WHEN NEW.id IS NOT OLD.id
    OR NEW.workspace_id IS NOT OLD.workspace_id
    OR NEW.session_id IS NOT OLD.session_id
    OR NEW.creator IS NOT OLD.creator
    OR NEW.created_at IS NOT OLD.created_at
BEGIN
    SELECT RAISE(ABORT, 'an Agent block keeps its workspace, its session and its creator');
END;
CREATE TRIGGER agents_are_not_deleted BEFORE DELETE ON agents
BEGIN
    SELECT RAISE(ABORT, 'Agent blocks are never deleted');
END;
CREATE TRIGGER agents_start_with_an_empty_transcript BEFORE INSERT ON agents
WHEN NEW.transcript_len IS NOT 0
BEGIN
    SELECT RAISE(ABORT, 'an Agent block starts with an empty transcript');
END;

CREATE TABLE agent_transcript_items (
    block_id TEXT NOT NULL REFERENCES agents (id),
    item_index INTEGER NOT NULL CHECK (item_index >= 1),
    kind TEXT NOT NULL CHECK (length(kind) > 0),
    entry TEXT NOT NULL CHECK (json_valid(entry) AND json_type(entry) IS 'object'
        AND json_extract(entry, '$.kind') IS kind
        AND length(CAST(entry AS BLOB)) <= 1048576),
    truncated INTEGER NOT NULL CHECK (truncated IN (0, 1)),
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (block_id, item_index)
) STRICT;
CREATE TRIGGER agent_transcript_items_have_no_gap BEFORE INSERT ON agent_transcript_items
WHEN NEW.item_index IS NOT
    (SELECT transcript_len + 1 FROM agents WHERE id = NEW.block_id)
BEGIN
    SELECT RAISE(ABORT, 'a transcript item takes the index after its block''s last item');
END;
CREATE TRIGGER agent_transcript_items_are_not_changed BEFORE UPDATE ON agent_transcript_items
BEGIN
    SELECT RAISE(ABORT, 'transcript items are never changed');
END;
CREATE TRIGGER agent_transcript_items_are_not_deleted BEFORE DELETE ON agent_transcript_items
BEGIN
    SELECT RAISE(ABORT, 'transcript items are never deleted');
END;
CREATE TRIGGER agents_count_their_transcript BEFORE UPDATE OF transcript_len ON agents
WHEN NEW.transcript_len IS NOT coalesce(
    (SELECT max(item_index) FROM agent_transcript_items WHERE block_id = NEW.id), 0)
BEGIN
    SELECT RAISE(ABORT, 'an Agent block''s transcript length is the index of its last item');
END;

CREATE TABLE approvals_rebuilt (
    id TEXT PRIMARY KEY CHECK (substr(id, 1, 4) = 'apr_' AND length(id) = 30),
    workspace_id TEXT NOT NULL REFERENCES workspaces (id),
    session_id TEXT NOT NULL REFERENCES sessions (id),
    requester TEXT NOT NULL
        CHECK (json_valid(requester) AND json_type(requester) IS 'object'),
    block_id TEXT REFERENCES minted_ids (id)
        CHECK (block_id IS NULL OR substr(block_id, 1, 4) = 'blk_'),
    action_kind TEXT NOT NULL CHECK (length(action_kind) > 0),
    action TEXT NOT NULL CHECK (json_valid(action) AND json_type(action) IS 'object'
        AND json_type(action, '$.kind') IS 'text'
        AND json_extract(action, '$.kind') IS action_kind),
    state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'denied')),
    decided_by TEXT CHECK (decided_by IS NULL OR (json_valid(decided_by)
        AND json_type(decided_by) IS 'object'
        AND json_type(decided_by, '$.kind') IS 'text')),
    requested_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK (expires_at > requested_at),
    decided_at INTEGER,
    CHECK ((state = 'pending') = (decided_by IS NULL)),
    CHECK ((state = 'pending') = (decided_at IS NULL)),
    CHECK (NOT (state = 'approved' AND json_extract(decided_by, '$.kind') IS 'timeout'))
) STRICT;
INSERT INTO approvals_rebuilt (id, workspace_id, session_id, requester, block_id, action_kind,
    action, state, decided_by, requested_at, expires_at, decided_at)
SELECT id, workspace_id, session_id, requester, block_id, action_kind, action, state,
    decided_by, requested_at, expires_at, decided_at
FROM approvals ORDER BY rowid;
DROP TABLE approvals;
ALTER TABLE approvals_rebuilt RENAME TO approvals;
CREATE INDEX approvals_by_workspace ON approvals (workspace_id, requested_at);
CREATE INDEX approvals_pending_by_expiry ON approvals (expires_at) WHERE state = 'pending';
CREATE TRIGGER approvals_are_not_deleted BEFORE DELETE ON approvals
BEGIN
    SELECT RAISE(ABORT, 'approvals are never deleted, so no approval ID is minted twice');
END;
CREATE TRIGGER settled_approvals_are_not_changed BEFORE UPDATE ON approvals
WHEN OLD.state <> 'pending'
BEGIN
    SELECT RAISE(ABORT, 'a settled approval is never changed');
END;
CREATE TRIGGER approvals_keep_their_request BEFORE UPDATE ON approvals
WHEN NEW.id IS NOT OLD.id
    OR NEW.workspace_id IS NOT OLD.workspace_id
    OR NEW.session_id IS NOT OLD.session_id
    OR NEW.requester IS NOT OLD.requester
    OR NEW.block_id IS NOT OLD.block_id
    OR NEW.action_kind IS NOT OLD.action_kind
    OR NEW.action IS NOT OLD.action
    OR NEW.requested_at IS NOT OLD.requested_at
    OR NEW.expires_at IS NOT OLD.expires_at
BEGIN
    SELECT RAISE(ABORT, 'an approval keeps what was requested; only its decision is recorded');
END;

ALTER TABLE queries ADD COLUMN origin_block_id TEXT REFERENCES agents (id)
    CHECK (origin_block_id IS NULL OR attribution IS NOT NULL);
CREATE TRIGGER queries_keep_their_origin_block BEFORE UPDATE OF origin_block_id ON queries
WHEN NEW.origin_block_id IS NOT OLD.origin_block_id
BEGIN
    SELECT RAISE(ABORT, 'a query keeps the Agent block it was queued from');
END;
ALTER TABLE artifacts ADD COLUMN origin_block_id TEXT REFERENCES agents (id)
    CHECK (origin_block_id IS NULL OR attribution IS NOT NULL);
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
