//! The query policy of agent requests: what an agent query may read and the
//! bounds it runs within.
//!
//! Every request of the agent query operation is an agent request, whoever
//! sends it, and the service decides it with [`QueryPolicy::decide`] before
//! it writes anything: a refusal leaves no block, no query and no event.
//! An allowed request runs through the same execution path as every other
//! query, read-only, with the [`Limits`] the decision answers:
//!
//! - the caps of its artifact are the lower of the daemon's caps and the
//!   policy's, each limit on its own, so a policy never raises a cap of the
//!   daemon; a result beyond them is kept up to the cap with `truncated`
//!   true, as any capped result;
//! - its statement timeout is the policy's, recorded with the query, so a
//!   statement that runs longer ends `failed` with `statement_timeout`;
//! - it has no row limit of its own, so a long result is capped instead of
//!   failing with `row_limit`.
//!
//! The policy of this version is [`QueryPolicy::DEFAULT`] for every
//! workspace: [`DEFAULT_MAX_ROWS`] rows, [`DEFAULT_MAX_BYTES`] bytes and a
//! timeout of [`DEFAULT_STATEMENT_TIMEOUT_MS`] milliseconds, on every source
//! registered in the workspace of the request.
//! A source of another workspace is refused as unknown, with
//! `unknown_source`, as every operation of a session refuses it, so the
//! refusal does not tell that the source exists.
//!
//! The decision reads only the policy, the workspace and the source record:
//! never the statement's text, its comments or literals, nor the client
//! label of the request, so no text a request carries changes its outcome.
//! A write or a text of several statements is not the policy's to refuse:
//! the connector's read-only check refuses it when the query runs, and the
//! query ends `failed` with `read_only`, as every query does.

use noetaxis_protocol::{ErrorBody, ErrorCode};

use crate::artifact::Caps;
use crate::id::WorkspaceId;
use crate::store::Source;

/// The most rows the artifact of an agent query keeps under the default
/// policy.
pub const DEFAULT_MAX_ROWS: u64 = 10_000;

/// The most bytes the artifact of an agent query keeps under the default
/// policy: 16 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// How long the statement of an agent query may run under the default
/// policy, in milliseconds.
pub const DEFAULT_STATEMENT_TIMEOUT_MS: u64 = 30_000;

/// The bounds of the agent queries of a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryPolicy {
    /// The most rows the artifact of one agent query keeps.
    pub max_rows: u64,
    /// The most bytes the artifact of one agent query keeps.
    pub max_bytes: u64,
    /// How long the statement of one agent query may run, in milliseconds.
    pub statement_timeout_ms: u64,
}

/// What an allowed agent query runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The caps of its artifact: the lower of the daemon's and the policy's.
    pub caps: Caps,
    /// Its statement timeout, in milliseconds.
    pub statement_timeout_ms: u64,
}

impl QueryPolicy {
    /// The policy of every workspace in this version.
    pub const DEFAULT: Self = Self {
        max_rows: DEFAULT_MAX_ROWS,
        max_bytes: DEFAULT_MAX_BYTES,
        statement_timeout_ms: DEFAULT_STATEMENT_TIMEOUT_MS,
    };

    /// Decides an agent query of the workspace `workspace_id` on `source`,
    /// for a daemon whose artifacts are capped at `daemon_caps`: the limits
    /// it runs with, or the refusal of a source the policy does not allow.
    pub fn decide(
        &self,
        workspace_id: &WorkspaceId,
        source: &Source,
        daemon_caps: Caps,
    ) -> Result<Limits, ErrorBody> {
        if source.workspace_id != *workspace_id {
            return Err(ErrorBody::new(
                ErrorCode::UnknownSource,
                format!("no source has the ID {}", source.id),
            ));
        }
        Ok(Limits {
            caps: Caps {
                max_rows: daemon_caps.max_rows.min(self.max_rows),
                max_bytes: daemon_caps.max_bytes.min(self.max_bytes),
            },
            statement_timeout_ms: self.statement_timeout_ms,
        })
    }
}

impl Default for QueryPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::SourceId;
    use crate::store::SourceKind;

    fn source(workspace_id: &WorkspaceId) -> Source {
        Source {
            id: SourceId::mint().unwrap(),
            workspace_id: workspace_id.clone(),
            name: "shop".to_owned(),
            kind: SourceKind::Sqlite,
            location: "/data/shop.sqlite3".to_owned(),
            credential: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn the_default_policy_is_finite() {
        assert_eq!(
            QueryPolicy::default(),
            QueryPolicy {
                max_rows: 10_000,
                max_bytes: 16_777_216,
                statement_timeout_ms: 30_000,
            }
        );
    }

    #[test]
    fn the_caps_are_the_lower_of_the_daemon_and_the_policy_each_on_its_own() {
        let workspace = WorkspaceId::mint().unwrap();
        let source = source(&workspace);
        let policy = QueryPolicy::DEFAULT;
        let wide = Caps {
            max_rows: 10_000_000,
            max_bytes: 1 << 30,
        };
        assert_eq!(
            policy.decide(&workspace, &source, wide).unwrap(),
            Limits {
                caps: Caps {
                    max_rows: DEFAULT_MAX_ROWS,
                    max_bytes: DEFAULT_MAX_BYTES,
                },
                statement_timeout_ms: DEFAULT_STATEMENT_TIMEOUT_MS,
            }
        );
        let narrow = Caps {
            max_rows: 5,
            max_bytes: 1 << 30,
        };
        assert_eq!(
            policy.decide(&workspace, &source, narrow).unwrap().caps,
            Caps {
                max_rows: 5,
                max_bytes: DEFAULT_MAX_BYTES,
            }
        );
    }

    #[test]
    fn a_source_of_another_workspace_is_refused_as_unknown() {
        let workspace = WorkspaceId::mint().unwrap();
        let other = source(&WorkspaceId::mint().unwrap());
        let refused = QueryPolicy::DEFAULT
            .decide(&workspace, &other, Caps::default())
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::UnknownSource);
        assert_eq!(
            refused.message,
            format!("no source has the ID {}", other.id)
        );
    }
}
