//! The store's writes and reads of approvals, and of the approval policy of
//! a workspace.
//!
//! # Approvals
//!
//! An approval is a request that waits for a person's decision.
//! [`Store::request_approval_keyed`] records it [`ApprovalState::Pending`]
//! in the workspace of its open session, with its `approval.requested`
//! event, in one keyed transaction, so a retry of the key records neither
//! again.
//! Its `apr_` ID is drawn again while the `approvals` table already holds
//! the drawn ID: approvals are never deleted, so the table is the ledger of
//! their IDs (see migration 8 for why they are not in `minted_ids`).
//! It expires the approval's timeout after it was requested
//! ([`Approval::expires_at`]); the store does not act on that time itself.
//!
//! [`Store::settle_approval`] moves a pending approval exactly once, to
//! [`ApprovalState::Approved`] or [`ApprovalState::Denied`], with who or
//! what decided it and when, and records its one `approval.approved` or
//! `approval.denied` event in the same transaction.
//! The move is an `UPDATE` of the pending row only, so of two decisions
//! that race, in this process or another, exactly one moves it.
//! A decision on a settled approval changes nothing and records no event:
//! the same decision answers [`SettleOutcome::AlreadySame`] and another one
//! [`SettleOutcome::Conflict`], each with the approval as it stands.
//! The timeout only ever denies: settling an approval as approved with the
//! timeout as its decider is refused with
//! [`StoreError::TimeoutNeverApproves`], and the table refuses such a row.
//!
//! The block an approval belongs to is a block of its workspace: an SQL or
//! Table block, or the Agent block of a Claude Code tool permission, whose
//! approval of the action `claude_code_tool` the `agents` submodule requests
//! with the permission's transcript item in one transaction
//! ([`Store::request_agent_permission_keyed`]).
//!
//! Every event of an approval has the payload `{"approval": ...}`, the
//! approval after its transition in its form on the wire
//! ([`Approval::to_value`]).
//! Approvals belong to their workspace, so their events advance its
//! sequence; the rows themselves are never deleted, and event retention
//! deletes only their events.
//!
//! # Approval policies
//!
//! A workspace has at most one approval policy ([`ApprovalPolicy`]); without
//! one it runs under the default policy.
//! Setting and resetting it ([`Store::set_approval_policy`],
//! [`Store::reset_approval_policy`]) are administrative writes, like the
//! query policy's: each is one `BEGIN IMMEDIATE` transaction that advances
//! no sequence and records no event, and a refused one changes nothing.
//! A policy is refused unless it passes [`ApprovalPolicy::check`].

use std::fmt;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use super::agents::find_agent;
use super::{
    Committed, EventKind, KeyedWrite, MINT_ATTEMPTS, Store, StoreError, at, corrupt, query_rows,
    record_event, require_block, require_open_session, require_session, require_workspace,
    stored_count, stored_id, stored_name, unix_millis,
};
use crate::id::{ApprovalId, BlockId, DeviceId, SessionId, WorkspaceId};
use crate::policy::ApprovalPolicy;

/// Where an approval stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalState {
    /// Waiting for a decision.
    Pending,
    /// Approved by a person.
    Approved,
    /// Denied by a person or by its timeout.
    Denied,
}

impl ApprovalState {
    /// Every state, in declaration order.
    pub const ALL: [Self; 3] = [Self::Pending, Self::Approved, Self::Denied];

    /// The state as the store writes it, which is also its name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }

    /// The state the store wrote as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }
}

impl fmt::Display for ApprovalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The state a decision settles an approval in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Settlement {
    /// The approval is approved.
    Approved,
    /// The approval is denied.
    Denied,
}

impl Settlement {
    /// The state of the approval once it is settled.
    pub fn state(self) -> ApprovalState {
        match self {
            Self::Approved => ApprovalState::Approved,
            Self::Denied => ApprovalState::Denied,
        }
    }

    /// The kind of the event that records the settlement.
    pub fn event_kind(self) -> EventKind {
        match self {
            Self::Approved => EventKind::ApprovalApproved,
            Self::Denied => EventKind::ApprovalDenied,
        }
    }
}

/// Who or what decided an approval.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ApprovalDecider {
    /// The owner of the daemon's state directory, a client of the local
    /// listener with the local token.
    LocalOwner,
    /// An enrolled device on the remote listener.
    Device {
        /// The device.
        device_id: DeviceId,
    },
    /// The approval's timeout, which only ever denies.
    Timeout,
}

impl ApprovalDecider {
    /// The decider as the JSON object of the `decided_by` column, which is
    /// also its form on the wire.
    pub fn to_value(&self) -> Value {
        match self {
            Self::LocalOwner => json!({ "kind": "local_owner" }),
            Self::Device { device_id } => {
                json!({ "kind": "device", "device_id": device_id.as_str() })
            }
            Self::Timeout => json!({ "kind": "timeout" }),
        }
    }

    /// Reads the decider from the JSON text of the `decided_by` column, or
    /// says what is wrong with it.
    fn from_json(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text)
            .map_err(|error| format!("the decider is not JSON: {error}"))?;
        match value.get("kind").and_then(Value::as_str) {
            Some("local_owner") => Ok(Self::LocalOwner),
            Some("timeout") => Ok(Self::Timeout),
            Some("device") => {
                let device_id = value
                    .get("device_id")
                    .and_then(Value::as_str)
                    .ok_or("the device decider has no `device_id` string")?;
                Ok(Self::Device {
                    device_id: DeviceId::parse(device_id).map_err(|error| error.to_string())?,
                })
            }
            Some(kind) => Err(format!("the decider kind `{kind}` is unknown")),
            None => Err("the decider has no `kind` string".to_owned()),
        }
    }
}

/// An approval to request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApproval {
    /// Who asks for it, as the JSON object of an attribution the caller
    /// builds from the principal it authenticated.
    pub requester: Value,
    /// The block it belongs to, a block of the session's workspace, if any.
    pub block_id: Option<BlockId>,
    /// What it asks, a JSON object whose `kind` names the kind of action.
    pub action: Value,
    /// How long it waits for a decision, in milliseconds, at least 1.
    pub timeout_ms: u64,
}

/// An approval, as the store records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// Its ID, minted when it was requested and never reused.
    pub id: ApprovalId,
    /// The workspace it belongs to.
    pub workspace_id: WorkspaceId,
    /// The session it was requested in.
    pub session_id: SessionId,
    /// Who asked for it, the JSON object of an attribution.
    pub requester: Value,
    /// The block it belongs to, if any.
    pub block_id: Option<BlockId>,
    /// The kind of action it asks, the `kind` of `action`.
    pub action_kind: String,
    /// What it asks, a JSON object.
    pub action: Value,
    /// Where it stands.
    pub state: ApprovalState,
    /// Who or what decided it; `None` while it is pending.
    pub decided_by: Option<ApprovalDecider>,
    /// When it was requested, in Unix milliseconds.
    pub requested_at: i64,
    /// When its timeout denies it if no one decided it before, in Unix
    /// milliseconds.
    pub expires_at: i64,
    /// When it was decided, in Unix milliseconds; `None` while it is
    /// pending.
    pub decided_at: Option<i64>,
}

impl Approval {
    /// The approval in its form on the wire, the protocol's `Approval`, as
    /// the payload of its events carries it.
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id.as_str(),
            "workspace_id": self.workspace_id.as_str(),
            "session_id": self.session_id.as_str(),
            "requester": self.requester,
            "block_id": self.block_id.as_ref().map(BlockId::as_str),
            "action": self.action,
            "state": self.state.as_str(),
            "decided_by": self.decided_by.as_ref().map(ApprovalDecider::to_value),
            "requested_at": self.requested_at,
            "expires_at": self.expires_at,
            "decided_at": self.decided_at,
        })
    }
}

/// What a decision on an approval did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleOutcome {
    /// The approval was pending and is settled now, with its one event.
    Settled(Committed<Approval>),
    /// The approval was settled before in the same state; nothing changed
    /// and no event was recorded.
    AlreadySame(Approval),
    /// The approval was settled before in the other state; nothing changed
    /// and no event was recorded.
    Conflict(Approval),
    /// No approval has the ID.
    Unknown,
}

impl Store {
    /// Requests the approval `new` in the open session `session_id`, in its
    /// workspace, as a keyed write under `key` for the request
    /// `fingerprint`, storing the response `render` makes of what it
    /// committed, and records its [`EventKind::ApprovalRequested`] event;
    /// see "Approvals" in the module documentation.
    ///
    /// A block it names, an SQL, Table or Agent block, must belong to the
    /// session's workspace; another one is refused as unknown.
    pub fn request_approval_keyed<E: fmt::Display>(
        &self,
        session_id: &SessionId,
        new: &NewApproval,
        key: &str,
        fingerprint: &str,
        render: impl FnOnce(&Committed<Approval>) -> Result<String, E>,
    ) -> Result<KeyedWrite<Approval>, StoreError> {
        self.write_keyed(
            key,
            fingerprint,
            |transaction, path| insert_approval(transaction, path, session_id, new),
            |approval| &approval.workspace_id,
            render,
        )
    }

    /// Settles the approval `id` as `to`, decided by `decider` at
    /// `decided_at`, in Unix milliseconds, when it is pending, and records
    /// its one event;
    /// see "Approvals" in the module documentation.
    pub fn settle_approval(
        &self,
        id: &ApprovalId,
        to: Settlement,
        decider: &ApprovalDecider,
        decided_at: i64,
    ) -> Result<SettleOutcome, StoreError> {
        if to == Settlement::Approved && *decider == ApprovalDecider::Timeout {
            return Err(StoreError::TimeoutNeverApproves { id: id.clone() });
        }
        self.transact(|transaction, path| {
            let moved = transaction
                .execute(
                    "UPDATE approvals SET state = ?2, decided_by = ?3, decided_at = ?4 \
                     WHERE id = ?1 AND state = 'pending'",
                    params![
                        id.as_str(),
                        to.state().as_str(),
                        decider.to_value().to_string(),
                        decided_at
                    ],
                )
                .map_err(at(path, "settle the approval"))?;
            let Some(approval) = read_approval(transaction, path, id)? else {
                return Ok((SettleOutcome::Unknown, None));
            };
            if moved == 0 {
                let outcome = if approval.state == to.state() {
                    SettleOutcome::AlreadySame(approval)
                } else {
                    SettleOutcome::Conflict(approval)
                };
                return Ok((outcome, None));
            }
            let event = record_event(
                transaction,
                path,
                &approval.workspace_id,
                to.event_kind(),
                approval.id.as_str(),
                json!({ "approval": approval.to_value() }),
                decided_at,
            )?;
            let workspace_id = approval.workspace_id.clone();
            Ok((
                SettleOutcome::Settled(Committed::one(approval, event)),
                Some(workspace_id),
            ))
        })
    }

    /// The approval `id`.
    pub fn approval(&self, id: &ApprovalId) -> Result<Approval, StoreError> {
        self.read(|connection, path| {
            read_approval(connection, path, id)?
                .ok_or_else(|| StoreError::UnknownApproval { id: id.clone() })
        })
    }

    /// The approvals of the workspace `workspace_id`, in the order they were
    /// requested; only the pending ones when `pending_only`.
    pub fn approvals(
        &self,
        workspace_id: &WorkspaceId,
        pending_only: bool,
    ) -> Result<Vec<Approval>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            query_rows(
                connection,
                path,
                "read the approvals",
                &format!(
                    "SELECT {APPROVAL_COLUMNS} FROM approvals \
                     WHERE workspace_id = ?1 AND (?2 = 0 OR state = 'pending') \
                     ORDER BY requested_at, rowid"
                ),
                params![workspace_id.as_str(), pending_only],
                approval_row,
                approval_from,
            )
        })
    }

    /// Every pending approval of every workspace, the one that expires first
    /// first, for the timers of a starting daemon.
    pub fn pending_approvals(&self) -> Result<Vec<Approval>, StoreError> {
        self.read(|connection, path| {
            query_rows(
                connection,
                path,
                "read the pending approvals",
                &format!(
                    "SELECT {APPROVAL_COLUMNS} FROM approvals \
                     WHERE state = 'pending' ORDER BY expires_at, rowid"
                ),
                [],
                approval_row,
                approval_from,
            )
        })
    }

    /// The approval policy set for the workspace `workspace_id`, or `None`
    /// when it has none and runs under the default policy; see "Approval
    /// policies" in the module documentation.
    pub fn approval_policy(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Result<Option<ApprovalPolicy>, StoreError> {
        self.read(|connection, path| {
            require_workspace(connection, path, workspace_id)?;
            read_approval_policy(connection, path, workspace_id)
        })
    }

    /// Sets the approval policy of the workspace `workspace_id` to `policy`,
    /// replacing the one it had; see "Approval policies" in the module
    /// documentation.
    ///
    /// A policy outside its bounds is refused with
    /// [`StoreError::InvalidApprovalPolicy`].
    pub fn set_approval_policy(
        &self,
        workspace_id: &WorkspaceId,
        policy: &ApprovalPolicy,
    ) -> Result<(), StoreError> {
        policy
            .check()
            .map_err(|reason| StoreError::InvalidApprovalPolicy { reason })?;
        let timeout_ms =
            i64::try_from(policy.timeout_ms).map_err(|_| StoreError::InvalidApprovalPolicy {
                reason: format!(
                    "the approval timeout {} is too large to keep",
                    policy.timeout_ms
                ),
            })?;
        let tools = Value::from(policy.claude_code_allowed_tools.clone()).to_string();
        self.write_unsequenced(|transaction, path| {
            require_workspace(transaction, path, workspace_id)?;
            transaction
                .execute(
                    "INSERT INTO workspace_approval_policies (workspace_id, timeout_ms, \
                     claude_code_allowed_tools, updated_at) VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT (workspace_id) DO UPDATE SET timeout_ms = excluded.timeout_ms, \
                     claude_code_allowed_tools = excluded.claude_code_allowed_tools, \
                     updated_at = excluded.updated_at",
                    params![workspace_id.as_str(), timeout_ms, tools, unix_millis()],
                )
                .map_err(at(path, "record the approval policy"))?;
            Ok(())
        })
    }

    /// Removes the approval policy of the workspace `workspace_id`, so it
    /// runs under the default policy again, and answers whether it had one;
    /// see "Approval policies" in the module documentation.
    pub fn reset_approval_policy(&self, workspace_id: &WorkspaceId) -> Result<bool, StoreError> {
        self.write_unsequenced(|transaction, path| {
            require_workspace(transaction, path, workspace_id)?;
            let removed = transaction
                .execute(
                    "DELETE FROM workspace_approval_policies WHERE workspace_id = ?1",
                    [workspace_id.as_str()],
                )
                .map_err(at(path, "remove the approval policy"))?;
            Ok(removed > 0)
        })
    }
}

/// Inserts the pending approval `new` in the open session `session_id` and
/// its [`EventKind::ApprovalRequested`] event.
fn insert_approval(
    transaction: &Connection,
    path: &Path,
    session_id: &SessionId,
    new: &NewApproval,
) -> Result<Committed<Approval>, StoreError> {
    let workspace_id = require_session(transaction, path, session_id)?.workspace_id;
    require_open_session(transaction, path, &workspace_id, session_id)?;
    if let Some(block_id) = &new.block_id {
        let block_workspace = match require_block(transaction, path, block_id) {
            Ok(block) => Some(block.workspace_id),
            Err(StoreError::UnknownBlock { .. }) => {
                find_agent(transaction, path, block_id)?.map(|agent| agent.workspace_id)
            }
            Err(error) => return Err(error),
        };
        if block_workspace.as_ref() != Some(&workspace_id) {
            // A block of another workspace is not told apart from an unknown
            // one.
            return Err(StoreError::UnknownBlock {
                id: block_id.clone(),
            });
        }
    }
    insert_pending_approval(transaction, path, &workspace_id, session_id, new)
}

/// Inserts the pending approval `new` in the session `session_id` of the
/// workspace `workspace_id`, which the caller checked, with its
/// [`EventKind::ApprovalRequested`] event, drawing its ID again while the
/// table holds the drawn one.
pub(super) fn insert_pending_approval(
    transaction: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
    session_id: &SessionId,
    new: &NewApproval,
) -> Result<Committed<Approval>, StoreError> {
    let requested_at = unix_millis();
    let timeout = i64::try_from(new.timeout_ms).unwrap_or(i64::MAX);
    let expires_at = requested_at.saturating_add(timeout);
    let requester = new.requester.to_string();
    let action = new.action.to_string();
    for _ in 0..MINT_ATTEMPTS {
        let id = ApprovalId::mint()?;
        let inserted = transaction
            .execute(
                "INSERT INTO approvals (id, workspace_id, session_id, requester, block_id, \
                 action_kind, action, state, decided_by, requested_at, expires_at, decided_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, json_extract(?6, '$.kind'), ?6, 'pending', NULL, \
                 ?7, ?8, NULL) ON CONFLICT (id) DO NOTHING",
                params![
                    id.as_str(),
                    workspace_id.as_str(),
                    session_id.as_str(),
                    requester,
                    new.block_id.as_ref().map(BlockId::as_str),
                    action,
                    requested_at,
                    expires_at
                ],
            )
            .map_err(at(path, "insert the approval"))?;
        if inserted == 0 {
            continue;
        }
        let approval = read_approval(transaction, path, &id)?.ok_or_else(|| {
            corrupt(
                path,
                format!("approval {id} cannot be read back after its insert"),
            )
        })?;
        let event = record_event(
            transaction,
            path,
            workspace_id,
            EventKind::ApprovalRequested,
            id.as_str(),
            json!({ "approval": approval.to_value() }),
            requested_at,
        )?;
        return Ok(Committed::one(approval, event));
    }
    Err(StoreError::ApprovalIdExhausted {
        attempts: MINT_ATTEMPTS,
    })
}

/// The approval `id`, if there is one.
pub(super) fn read_approval(
    connection: &Connection,
    path: &Path,
    id: &ApprovalId,
) -> Result<Option<Approval>, StoreError> {
    Ok(query_rows(
        connection,
        path,
        "read the approval",
        &format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE id = ?1"),
        [id.as_str()],
        approval_row,
        approval_from,
    )?
    .into_iter()
    .next())
}

/// The approval policy of the workspace `workspace_id`, if it has one.
fn read_approval_policy(
    connection: &Connection,
    path: &Path,
    workspace_id: &WorkspaceId,
) -> Result<Option<ApprovalPolicy>, StoreError> {
    let row: Option<(i64, String)> = connection
        .query_row(
            "SELECT timeout_ms, claude_code_allowed_tools FROM workspace_approval_policies \
             WHERE workspace_id = ?1",
            [workspace_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(at(path, "read the approval policy"))?;
    let Some((timeout_ms, tools)) = row else {
        return Ok(None);
    };
    let claude_code_allowed_tools: Vec<String> = serde_json::from_str(&tools).map_err(|error| {
        corrupt(
            path,
            format!(
                "the approval policy of workspace {workspace_id} has a Claude Code allow list \
                 that is not a JSON array of names: {error}"
            ),
        )
    })?;
    Ok(Some(ApprovalPolicy {
        timeout_ms: stored_count(path, "an approval policy's timeout", timeout_ms)?,
        claude_code_allowed_tools,
    }))
}

const APPROVAL_COLUMNS: &str = "id, workspace_id, session_id, requester, block_id, action_kind, \
                                action, state, decided_by, requested_at, expires_at, decided_at";

struct ApprovalRow {
    id: String,
    workspace_id: String,
    session_id: String,
    requester: String,
    block_id: Option<String>,
    action_kind: String,
    action: String,
    state: String,
    decided_by: Option<String>,
    requested_at: i64,
    expires_at: i64,
    decided_at: Option<i64>,
}

fn approval_row(row: &Row<'_>) -> rusqlite::Result<ApprovalRow> {
    Ok(ApprovalRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        session_id: row.get(2)?,
        requester: row.get(3)?,
        block_id: row.get(4)?,
        action_kind: row.get(5)?,
        action: row.get(6)?,
        state: row.get(7)?,
        decided_by: row.get(8)?,
        requested_at: row.get(9)?,
        expires_at: row.get(10)?,
        decided_at: row.get(11)?,
    })
}

fn approval_from(path: &Path, row: ApprovalRow) -> Result<Approval, StoreError> {
    let json = |what: &str, text: &str| -> Result<Value, StoreError> {
        serde_json::from_str(text).map_err(|error| {
            corrupt(
                path,
                format!("approval {} has {what} that is not JSON: {error}", row.id),
            )
        })
    };
    let decided_by = row
        .decided_by
        .as_deref()
        .map(|text| {
            ApprovalDecider::from_json(text).map_err(|reason| {
                corrupt(
                    path,
                    format!("approval {} has an invalid decider: {reason}", row.id),
                )
            })
        })
        .transpose()?;
    Ok(Approval {
        id: stored_id(path, &row.id)?,
        workspace_id: stored_id(path, &row.workspace_id)?,
        session_id: stored_id(path, &row.session_id)?,
        requester: json("a requester", &row.requester)?,
        block_id: row
            .block_id
            .as_deref()
            .map(|id| stored_id(path, id))
            .transpose()?,
        action_kind: row.action_kind,
        action: json("an action", &row.action)?,
        state: stored_name(path, "approval state", &row.state, ApprovalState::parse)?,
        decided_by,
        requested_at: row.requested_at,
        expires_at: row.expires_at,
        decided_at: row.decided_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_and_deciders_round_trip_through_their_stored_form() {
        for state in ApprovalState::ALL {
            assert_eq!(ApprovalState::parse(state.as_str()), Some(state));
        }
        assert_eq!(ApprovalState::parse("withdrawn"), None);
        assert_eq!(Settlement::Approved.state(), ApprovalState::Approved);
        assert_eq!(Settlement::Denied.state(), ApprovalState::Denied);
        assert_eq!(
            Settlement::Approved.event_kind().as_str(),
            "approval.approved"
        );
        assert_eq!(Settlement::Denied.event_kind().as_str(), "approval.denied");
        for decider in [
            ApprovalDecider::LocalOwner,
            ApprovalDecider::Device {
                device_id: DeviceId::mint().unwrap(),
            },
            ApprovalDecider::Timeout,
        ] {
            let text = decider.to_value().to_string();
            assert_eq!(ApprovalDecider::from_json(&text), Ok(decider));
        }
        for refused in [
            "not json",
            "{}",
            r#"{"kind": "agent"}"#,
            r#"{"kind": "device"}"#,
            r#"{"kind": "device", "device_id": "ws_x"}"#,
        ] {
            assert!(ApprovalDecider::from_json(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn the_wire_form_of_an_approval_is_the_protocols() {
        let approval = Approval {
            id: ApprovalId::mint().unwrap(),
            workspace_id: WorkspaceId::mint().unwrap(),
            session_id: SessionId::mint().unwrap(),
            requester: json!({
                "kind": "agent",
                "principal": {"type": "local_owner"},
                "workspace_id": "ws_x",
                "session_id": "ses_x",
                "client": null,
            }),
            block_id: None,
            action_kind: "semantic_correction".to_owned(),
            action: json!({
                "kind": "semantic_correction",
                "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
                "relationship_key": "payments.user_id->users.id",
                "verdict": "rejected",
                "reason": null,
            }),
            state: ApprovalState::Denied,
            decided_by: Some(ApprovalDecider::Device {
                device_id: DeviceId::mint().unwrap(),
            }),
            requested_at: 10,
            expires_at: 310,
            decided_at: Some(20),
        };
        let wire: noetaxis_protocol::Approval =
            serde_json::from_value(approval.to_value()).unwrap();
        assert_eq!(serde_json::to_value(&wire).unwrap(), approval.to_value());
        assert_eq!(wire.state, noetaxis_protocol::ApprovalState::Denied);
        assert!(matches!(
            wire.decided_by,
            Some(noetaxis_protocol::ApprovalDecider::Device { .. })
        ));
        assert_eq!(wire.decided_at, Some(20));
    }
}
