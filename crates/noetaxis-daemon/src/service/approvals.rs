//! The approval operations of the service: proposing a semantic correction,
//! listing, showing and deciding approvals, showing the approval policy of a
//! workspace, and the timeout that denies an approval no one decided.
//! The approvals of Claude Code tool permissions are requested by the
//! `agents` module ("Tool permissions") and settled here like every other.
//!
//! # Proposing a correction
//!
//! A correction proposal ([`Service::propose_correction`]) is an agent
//! request, like an agent query: every request of the operation is one,
//! whoever sends it, its requester is an attribution with the principal the
//! transport authenticated, the workspace and the session of the request
//! and the client label of the body marked as reported by the client, and
//! the fingerprint of its idempotency key holds the principal.
//!
//! Before anything is written, a request whose key is not known yet is
//! checked in this order: the session is open; the source is a source of
//! the session's workspace (one of another workspace is refused as unknown,
//! `unknown_source`, as the query policy refuses it); its graph file has a
//! recorded discovery (`source_not_discovered`); and the latest view of its
//! graph holds exactly one relationship with the key
//! (`unknown_relationship`).
//! The graph is read under the lock of its source, off the async worker
//! threads, through the core's [`GraphStore::open_existing`], and never
//! written.
//! The workspace's approval policy is then read from the store, so a change
//! applies to the next request without a restart, and decides the request
//! ([`ApprovalPolicy::decide`] for [`ActionKind::SemanticCorrection`]): a
//! correction always needs an approval, so the daemon never applies one
//! without a decision, whatever the policy answers, and a denial would be
//! refused with `policy_denied`.
//! The pending approval, which expires the policy's `timeout_ms` after it was
//! requested, commits with its `approval.requested` event in one keyed store
//! write; the advanced signal is raised and the approval's timeout armed.
//!
//! # Deciding
//!
//! A decision ([`Service::decide_approval`]) is recorded with the principal
//! the transport authenticated as its decider, the local owner or the
//! enrolled device, never anything the body says.
//! Decisions and the timeout settle approvals one at a time, under one lock
//! of the service.
//! Under it the approval is read as it stands, and a pending approval whose
//! `expires_at` has come is first denied by its timeout; then:
//!
//! - a settled approval answers the same decision with the approval as it
//!   stands and no sequence number, with no event and no graph call, and
//!   refuses the other one with `approval_settled`;
//! - a pending approval denied moves to `denied` with its `approval.denied`
//!   event, and the graph is never touched;
//! - a pending correction approved first records its verdict through the
//!   core's [`GraphStore::decide`], the one path that writes a decision
//!   (ADR 0014), under the lock of its source and off the async worker
//!   threads, recorded by the decider and the approval
//!   (`local-owner via apr_...`, `device:dev_... via apr_...`), and only
//!   after that succeeded moves the approval to `approved` with its
//!   `approval.approved` event.
//!   A graph that already holds a decision recorded for the approval, left by
//!   an approval whose store write did not happen, is not decided again.
//!   A graph that refuses the verdict, because the source was removed or the
//!   key no longer names one relationship, is answered with `unknown_source`
//!   or `unknown_relationship`, and the approval stays pending until another
//!   decision or its timeout.
//! - a pending Claude Code tool permission of an Agent block, which the
//!   `agents` module requests, approved moves to `approved` with its
//!   `approval.approved` event, and touches no graph: the MCP server that
//!   waits for it reads it approved and allows the tool.
//!
//! Once a tool permission's approval is settled, by a decision or by its
//! timeout, the outcome is appended to its Agent block's transcript with
//! its event ([`Store::record_agent_permission_outcome`]): `allow` when it
//! was approved, `deny` when it was denied, with the approval and its
//! decider; the store records it once, and a failure to record it is logged
//! without changing the settled approval or the answer.
//!
//! The advanced signal is raised after each commit.
//!
//! [`Store::record_agent_permission_outcome`]: crate::store::Store::record_agent_permission_outcome
//!
//! # The timeout
//!
//! Each pending approval has one task that sleeps until its `expires_at`
//! and then, under the same lock, denies it with the decider `timeout` and
//! its `approval.denied` event, decided at its `expires_at` or later; an
//! approval settled meanwhile is left as it is.
//! The task ends when the service stops serving, without settling anything,
//! so a shutdown leaves every pending approval pending.
//! When the daemon starts, [`Service::resume_approvals`] denies every pending
//! approval whose `expires_at` passed while no daemon ran, and arms the
//! timeout of every other one with its original `expires_at`.
//! A timeout, a restart, a shutdown or an error never approves: only an
//! `approve` decision does.
//!
//! # Reads
//!
//! Listing and showing approvals and showing the approval policy read the
//! store only; none takes an idempotency key, and no operation writes the
//! approval policy, which only `noetaxisd workspace approvals` changes.
//!
//! [`ApprovalPolicy::decide`]: crate::policy::ApprovalPolicy::decide

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noetaxis_core::graph::NodeKind;
use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::intelligence::Verdict;
use noetaxis_protocol::{
    self as protocol, AGENT_ATTRIBUTION, ApprovalAction, ApprovalDecision, Attribution,
    CorrectionVerdict, DecideApprovalRequest, DecideApprovalResponse, ErrorBody, ErrorCode,
    IdempotencyKey, ListApprovalsResponse, MAX_CORRECTION_REASON_LEN, Principal,
    ProposeCorrectionRequest, ProposeCorrectionResponse, ShowApprovalPolicyResponse,
    ShowApprovalResponse,
};
use serde_json::json;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::{task, time};

use super::knowledge::read_view;
use super::queries::reported_client;
use super::sources::{off_thread, parse_source_id};
use super::{
    Lifecycle, Phase, Service, Signals, event_seq, fingerprint, internal, parse_response,
    parse_session_id, parse_workspace_id, render, store_error, to_value,
};
use crate::id::{ApprovalId, DeviceId, SourceId};
use crate::policy::{ActionKind, Outcome, PolicyPrincipal};
use crate::store::{
    self, Approval, ApprovalDecider, ApprovalState, KeyedWrite, NewApproval, SessionState,
    SettleOutcome, Settlement, Store, StoreError,
};

/// The kind of the action of a semantic correction, as an approval keeps it.
const SEMANTIC_CORRECTION: &str = "semantic_correction";

/// The kind of the action of a Claude Code tool permission, as an approval
/// keeps it.
const CLAUDE_CODE_TOOL: &str = "claude_code_tool";

/// The lock that decisions and timeouts hold while they settle an approval;
/// see "Deciding" in the module documentation.
#[derive(Debug, Clone, Default)]
pub(super) struct Settling(Arc<AsyncMutex<()>>);

/// What [`Service::resume_approvals`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Resumed {
    /// Pending approvals whose deadline had passed, now denied by their
    /// timeout.
    pub denied: usize,
    /// Pending approvals whose timeout is armed again.
    pub armed: usize,
}

/// A request that passed the checks that read the store, or the response
/// stored under its key.
enum Checked {
    /// The key was used before for the same request.
    Replayed(String),
    /// A new request on this source.
    Fresh(store::Source),
}

/// What one approval's timeout task needs, owned so it outlives the
/// request that armed it.
struct Timeout {
    store: Arc<Store>,
    signals: Signals,
    settling: Settling,
    phase: watch::Receiver<Phase>,
}

impl Service {
    /// Proposes the semantic correction `request` of `principal` in the open
    /// session `session_id` under the idempotency key `key`: checks its
    /// target, commits a pending approval with its event and arms its
    /// timeout; see "Proposing a correction" in the module documentation.
    pub async fn propose_correction(
        &self,
        session_id: &str,
        key: &IdempotencyKey,
        request: ProposeCorrectionRequest,
        principal: Principal,
    ) -> Result<ProposeCorrectionResponse, ErrorBody> {
        let session = parse_session_id(session_id)?;
        let fingerprint = fingerprint(
            "propose_correction",
            json!({
                "session_id": session.as_str(),
                "principal": to_value(&principal)?,
                "body": to_value(&request)?,
            }),
        );
        let key = key.as_str().to_owned();
        let ProposeCorrectionRequest {
            source_id,
            relationship_key,
            verdict,
            reason,
            client,
        } = request;
        if let Some(reason) = &reason {
            check_reason(reason)?;
        }
        let client = client
            .map(|label| reported_client(label, "a correction proposal"))
            .transpose()?;
        let source = parse_source_id(&source_id)?;

        let checked = {
            let (key, fingerprint, session) = (key.clone(), fingerprint.clone(), session.clone());
            self.blocking(move |store| {
                if let Some(response) = store
                    .keyed_response(&key, &fingerprint)
                    .map_err(store_error)?
                {
                    return Ok(Checked::Replayed(response));
                }
                let found = store.session(&session).map_err(store_error)?;
                if found.state == SessionState::Closed {
                    return Err(store_error(StoreError::SessionClosed { id: session }));
                }
                let registered = store.source(&source).map_err(store_error)?;
                if registered.workspace_id != found.workspace_id {
                    // A source of another workspace is not told apart from an
                    // unknown one.
                    return Err(unknown_source(&source));
                }
                Ok(Checked::Fresh(registered))
            })
            .await?
        };
        let registered = match checked {
            Checked::Replayed(response) => return parse_response(&response),
            Checked::Fresh(registered) => registered,
        };

        // Held until the approval is written, so the source is not removed
        // between the check of its graph and the write.
        let _source = self.sources.lock(&registered.id).await;
        let path = self.sources.graph_path(&registered.id);
        let (name, id, wanted) = (
            registered.name.clone(),
            registered.id.clone(),
            relationship_key.clone(),
        );
        off_thread(move || holds_one_relationship(&name, &id, &path, &wanted)).await?;

        let written = self
            .blocking(move |store| {
                let workspace_id = registered.workspace_id;
                let policy = store
                    .approval_policy(&workspace_id)
                    .map_err(store_error)?
                    .unwrap_or_default();
                let outcome = policy.decide(
                    &ActionKind::SemanticCorrection,
                    &policy_principal(store, &principal)?,
                );
                if outcome == Outcome::Deny {
                    tracing::info!(
                        workspace_id = %workspace_id,
                        source_id = %registered.id,
                        "correction proposal denied by the approval policy"
                    );
                    return Err(ErrorBody::new(
                        ErrorCode::PolicyDenied,
                        format!(
                            "the approval policy of workspace {workspace_id} does not allow \
                             semantic corrections"
                        ),
                    ));
                }
                // Allow is never answered for a correction, and would still
                // only request an approval: no correction is applied without
                // a decision.
                let requester = to_value(&Attribution {
                    kind: AGENT_ATTRIBUTION.to_owned(),
                    principal,
                    workspace_id: workspace_id.as_str().to_owned(),
                    session_id: session.as_str().to_owned(),
                    client,
                })?;
                let new = NewApproval {
                    requester,
                    block_id: None,
                    action: json!({
                        "kind": SEMANTIC_CORRECTION,
                        "source_id": registered.id.as_str(),
                        "relationship_key": relationship_key,
                        "verdict": verdict.as_str(),
                        "reason": reason,
                    }),
                    timeout_ms: policy.timeout_ms,
                };
                store
                    .request_approval_keyed(&session, &new, &key, &fingerprint, |committed| {
                        render(&ProposeCorrectionResponse {
                            approval: protocol_approval(&committed.record)
                                .map_err(|refusal| refusal.message)?,
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)
            })
            .await?;
        if let KeyedWrite::Applied { committed, .. } = &written {
            let approval = &committed.record;
            tracing::info!(
                approval_id = %approval.id,
                workspace_id = %approval.workspace_id,
                expires_at = approval.expires_at,
                "approval requested"
            );
            self.arm(approval.id.clone(), approval.expires_at);
        }
        self.answer(&written)
    }

    /// The approvals of the workspace `workspace_id`, in the order they were
    /// requested; only the pending ones when `pending_only`.
    pub async fn list_approvals(
        &self,
        workspace_id: &str,
        pending_only: bool,
    ) -> Result<ListApprovalsResponse, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        self.blocking(move |store| {
            let approvals = store.approvals(&id, pending_only).map_err(store_error)?;
            Ok(ListApprovalsResponse {
                approvals: approvals
                    .iter()
                    .map(protocol_approval)
                    .collect::<Result<_, _>>()?,
            })
        })
        .await
    }

    /// The approval `approval_id` as it stands.
    pub async fn show_approval(
        &self,
        approval_id: &str,
    ) -> Result<ShowApprovalResponse, ErrorBody> {
        let id = parse_approval_id(approval_id)?;
        self.blocking(move |store| {
            let approval = store.approval(&id).map_err(store_error)?;
            Ok(ShowApprovalResponse {
                approval: protocol_approval(&approval)?,
            })
        })
        .await
    }

    /// The approval policy of the workspace `workspace_id` in effect: the
    /// one set for it, or the default policy.
    pub async fn show_approval_policy(
        &self,
        workspace_id: &str,
    ) -> Result<ShowApprovalPolicyResponse, ErrorBody> {
        let id = parse_workspace_id(workspace_id)?;
        self.blocking(move |store| {
            let stored = store.approval_policy(&id).map_err(store_error)?;
            let is_default = stored.is_none();
            Ok(ShowApprovalPolicyResponse {
                workspace_id: id.as_str().to_owned(),
                policy: stored.unwrap_or_default().to_protocol(),
                is_default,
            })
        })
        .await
    }

    /// Decides the approval `approval_id` with the decision of `request`, in
    /// the name of `principal`, the principal the transport authenticated;
    /// see "Deciding" in the module documentation.
    pub async fn decide_approval(
        &self,
        approval_id: &str,
        request: DecideApprovalRequest,
        principal: Principal,
    ) -> Result<DecideApprovalResponse, ErrorBody> {
        let id = parse_approval_id(approval_id)?;
        let decider = decider_of(&principal)?;
        let to = match request.decision {
            ApprovalDecision::Approve => Settlement::Approved,
            ApprovalDecision::Deny => Settlement::Denied,
        };
        let _settling = self.settling.0.lock().await;
        let reading = id.clone();
        let mut approval = self
            .blocking(move |store| store.approval(&reading).map_err(store_error))
            .await?;
        if approval.state == ApprovalState::Pending && unix_millis() >= approval.expires_at {
            approval = deny_by_timeout(
                &self.store,
                &self.advanced,
                &approval.id,
                approval.expires_at,
            )
            .await?;
        }
        if approval.state != ApprovalState::Pending {
            return already_settled(approval, to);
        }
        if to == Settlement::Approved {
            self.apply(&approval, &decider).await?;
        }
        let (settling, by) = (id.clone(), decider.clone());
        let outcome = self
            .blocking(move |store| {
                store
                    .settle_approval(&settling, to, &by, unix_millis())
                    .map_err(store_error)
            })
            .await?;
        match outcome {
            SettleOutcome::Settled(committed) => {
                let seq = event_seq(&committed).map_err(internal)?;
                self.advanced(&committed.record.workspace_id, seq);
                tracing::info!(
                    approval_id = %committed.record.id,
                    workspace_id = %committed.record.workspace_id,
                    state = committed.record.state.as_str(),
                    decided_by = %decider_name(&decider),
                    "approval decided"
                );
                record_permission_outcome(&self.store, &self.advanced, &committed.record).await;
                Ok(DecideApprovalResponse {
                    approval: protocol_approval(&committed.record)?,
                    seq: Some(seq),
                })
            }
            SettleOutcome::AlreadySame(approval) | SettleOutcome::Conflict(approval) => {
                already_settled(approval, to)
            }
            SettleOutcome::Unknown => Err(unknown_approval(&id)),
        }
    }

    /// Denies every pending approval whose `expires_at` passed while no
    /// daemon ran and arms the timeout of every other one; see "The
    /// timeout" in the module documentation.
    ///
    /// `noetaxisd run` calls it once, on the runtime, before it serves.
    pub async fn resume_approvals(&self) -> Result<Resumed, ErrorBody> {
        let _settling = self.settling.0.lock().await;
        let pending = self
            .blocking(|store| store.pending_approvals().map_err(store_error))
            .await?;
        let mut resumed = Resumed::default();
        for approval in pending {
            if unix_millis() >= approval.expires_at {
                deny_by_timeout(
                    &self.store,
                    &self.advanced,
                    &approval.id,
                    approval.expires_at,
                )
                .await?;
                resumed.denied += 1;
            } else {
                self.arm(approval.id.clone(), approval.expires_at);
                resumed.armed += 1;
            }
        }
        Ok(resumed)
    }

    /// Spawns the task that denies the approval `id` at `expires_at` unless
    /// it was settled before.
    pub(super) fn arm(&self, id: ApprovalId, expires_at: i64) {
        let timeout = Timeout {
            store: Arc::clone(&self.store),
            signals: self.advanced.clone(),
            settling: self.settling.clone(),
            phase: self.lifecycle.phase.subscribe(),
        };
        tokio::spawn(timeout.run(id, expires_at));
    }

    /// Carries out what the pending `approval` asks before it is approved:
    /// records the verdict of a correction in its source's graph through
    /// [`GraphStore::decide`], recorded by `decider` and the approval, and
    /// nothing for a Claude Code tool permission; see "Deciding" in the
    /// module documentation.
    async fn apply(&self, approval: &Approval, decider: &ApprovalDecider) -> Result<(), ErrorBody> {
        let action: ApprovalAction =
            serde_json::from_value(approval.action.clone()).map_err(|error| {
                internal(format!(
                    "the action of approval {} is not of its shape: {error}",
                    approval.id
                ))
            })?;
        let (source_id, relationship_key, verdict) = match action {
            ApprovalAction::SemanticCorrection {
                source_id,
                relationship_key,
                verdict,
                ..
            } => (source_id, relationship_key, verdict),
            // The MCP server that waits for the approval allows the tool
            // once it reads it approved; the daemon itself does nothing.
            ApprovalAction::ClaudeCodeTool { .. } => return Ok(()),
            ApprovalAction::Unknown => {
                return Err(internal(format!(
                    "approval {} asks an action this daemon cannot carry out",
                    approval.id
                )));
            }
        };
        let source = parse_source_id(&source_id)?;
        let _source = self.sources.lock(&source).await;
        let reading = source.clone();
        let registered = self
            .blocking(move |store| store.source(&reading).map_err(store_error))
            .await?;
        if registered.workspace_id != approval.workspace_id {
            return Err(unknown_source(&source));
        }
        let path = self.sources.graph_path(&registered.id);
        let recorded_by = recorded_by(decider, &approval.id);
        let approval_id = approval.id.clone();
        off_thread(move || {
            record_verdict(
                &registered.id,
                &path,
                &relationship_key,
                verdict,
                &recorded_by,
                &approval_id,
            )
        })
        .await?;
        tracing::info!(
            approval_id = %approval.id,
            source_id = %source,
            "correction recorded in the graph"
        );
        Ok(())
    }
}

impl Timeout {
    /// Sleeps until `expires_at`, then denies the approval `id` unless it
    /// was settled before; ends at once, settling nothing, when the service
    /// stops serving.
    async fn run(mut self, id: ApprovalId, expires_at: i64) {
        loop {
            let left = expires_at.saturating_sub(unix_millis());
            if left <= 0 {
                break;
            }
            let wait = Duration::from_millis(u64::try_from(left).unwrap_or(u64::MAX));
            tokio::select! {
                biased;
                () = Lifecycle::reached(&mut self.phase, Phase::ShuttingDown) => return,
                () = time::sleep(wait) => {}
            }
        }
        let _settling = self.settling.0.lock().await;
        if *self.phase.borrow() != Phase::Serving {
            return;
        }
        match deny_by_timeout(&self.store, &self.signals, &id, expires_at).await {
            // Denied now, or settled before by a decision; or no longer
            // there.
            Ok(_) => {}
            Err(error) if error.code == ErrorCode::UnknownApproval => {}
            Err(error) => {
                tracing::warn!(
                    approval_id = %id,
                    error = %error,
                    "an approval timeout was not recorded"
                );
            }
        }
    }
}

/// Denies the pending approval `id`, whose `expires_at` has come, with the
/// decider `timeout`, and answers it as it stands after; an approval settled
/// meanwhile is answered as it stands.
async fn deny_by_timeout(
    store: &Arc<Store>,
    signals: &Signals,
    id: &ApprovalId,
    expires_at: i64,
) -> Result<Approval, ErrorBody> {
    let (settling_store, settling) = (Arc::clone(store), id.clone());
    let settled = task::spawn_blocking(move || {
        let decided_at = unix_millis().max(expires_at);
        settling_store.settle_approval(
            &settling,
            Settlement::Denied,
            &ApprovalDecider::Timeout,
            decided_at,
        )
    })
    .await
    .map_err(|error| internal(format!("a store task failed: {error}")))?
    .map_err(store_error)?;
    match settled {
        SettleOutcome::Settled(committed) => {
            let approval = committed.record;
            if let Some(event) = &committed.event {
                signals.raise(&event.workspace_id, event.seq);
            }
            tracing::info!(
                approval_id = %approval.id,
                workspace_id = %approval.workspace_id,
                "approval denied by its timeout"
            );
            record_permission_outcome(store, signals, &approval).await;
            Ok(approval)
        }
        SettleOutcome::AlreadySame(approval) | SettleOutcome::Conflict(approval) => Ok(approval),
        SettleOutcome::Unknown => Err(unknown_approval(id)),
    }
}

/// Appends the `permission_outcome` of the settled `approval` to its Agent
/// block's transcript, with its event, when it is a Claude Code tool
/// permission, and raises the advanced signal; any other approval records
/// nothing.
///
/// The approval is settled already, so a write that fails is logged and
/// changes no answer.
async fn record_permission_outcome(store: &Arc<Store>, signals: &Signals, approval: &Approval) {
    if !is_tool_permission(approval) {
        return;
    }
    let (store, id) = (Arc::clone(store), approval.id.clone());
    match task::spawn_blocking(move || store.record_agent_permission_outcome(&id)).await {
        Ok(Ok(committed)) => {
            if let Some(event) = &committed.event {
                signals.raise(&event.workspace_id, event.seq);
            }
        }
        Ok(Err(error)) => tracing::warn!(
            approval_id = %approval.id,
            error = %error,
            "the outcome of a tool permission was not recorded in its transcript"
        ),
        Err(error) => tracing::warn!(
            approval_id = %approval.id,
            error = %error,
            "a store task failed"
        ),
    }
}

/// Whether `approval` is the approval of a Claude Code tool permission of an
/// Agent block.
fn is_tool_permission(approval: &Approval) -> bool {
    approval.action_kind == CLAUDE_CODE_TOOL && approval.block_id.is_some()
}

/// The answer to the decision `to` on the settled `approval`: the approval
/// as it stands when it is settled the same way, else `approval_settled`.
fn already_settled(
    approval: Approval,
    to: Settlement,
) -> Result<DecideApprovalResponse, ErrorBody> {
    if approval.state == to.state() {
        return Ok(DecideApprovalResponse {
            approval: protocol_approval(&approval)?,
            seq: None,
        });
    }
    Err(ErrorBody::new(
        ErrorCode::ApprovalSettled,
        format!("approval {} was already {}", approval.id, approval.state),
    ))
}

/// Refuses a reason that is too long or holds a control character.
fn check_reason(reason: &str) -> Result<(), ErrorBody> {
    if reason.len() > MAX_CORRECTION_REASON_LEN || reason.chars().any(char::is_control) {
        return Err(ErrorBody::new(
            ErrorCode::InvalidRequest,
            format!(
                "the reason of a correction proposal is at most {MAX_CORRECTION_REASON_LEN} \
                 bytes, without control characters"
            ),
        ));
    }
    Ok(())
}

/// Refuses, on a blocking thread, a graph file `path` of the source `id`,
/// named `name`, without a recorded discovery, and a key `key` that names no
/// relationship of its latest view, or more than one.
fn holds_one_relationship(
    name: &str,
    id: &SourceId,
    path: &Path,
    key: &str,
) -> Result<(), ErrorBody> {
    let (_, view) = read_view(name, path)?;
    let held = view
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Relationship && node.relationship_key() == Some(key))
        .count();
    if held == 1 {
        Ok(())
    } else {
        Err(unknown_relationship(id, key))
    }
}

/// Records `verdict` on the relationship `key` of the graph file `path` of
/// the source `id`, recorded by `recorded_by`, through
/// [`GraphStore::decide`], unless the graph already holds a decision
/// recorded for the approval `approval_id`; runs on a blocking thread.
fn record_verdict(
    id: &SourceId,
    path: &Path,
    key: &str,
    verdict: CorrectionVerdict,
    recorded_by: &str,
    approval_id: &ApprovalId,
) -> Result<(), ErrorBody> {
    let unreadable = |error: &dyn std::fmt::Display| {
        internal(format!(
            "the graph of source {id} cannot be written: {error}"
        ))
    };
    if !path.is_file() {
        return Err(unknown_relationship(id, key));
    }
    let mut graph = GraphStore::open_existing(path).map_err(|error| unreadable(&error))?;
    let marker = via(approval_id);
    let recorded = graph
        .decisions()
        .map_err(|error| unreadable(&error))?
        .iter()
        .any(|record| record.key == key && record.decision.recorded_by.ends_with(&marker));
    if recorded {
        return Ok(());
    }
    let verdict = match verdict {
        CorrectionVerdict::Accepted => Verdict::Accepted,
        CorrectionVerdict::Rejected => Verdict::Rejected,
    };
    match graph.decide(key, verdict, recorded_by, SystemTime::now()) {
        Ok(_) => Ok(()),
        Err(noetaxis_core::Error::GraphInput { .. }) => Err(unknown_relationship(id, key)),
        Err(error) => Err(unreadable(&error)),
    }
}

/// Who recorded the decision in the graph: the decider and the approval,
/// such as `local-owner via apr_...` or `device:dev_... via apr_...`.
fn recorded_by(decider: &ApprovalDecider, approval_id: &ApprovalId) -> String {
    format!("{}{}", decider_name(decider), via(approval_id))
}

/// The end of every `recorded_by` of a decision made for `approval_id`.
fn via(approval_id: &ApprovalId) -> String {
    format!(" via {approval_id}")
}

/// The decider as the graph and the log name it.
fn decider_name(decider: &ApprovalDecider) -> String {
    match decider {
        ApprovalDecider::LocalOwner => "local-owner".to_owned(),
        ApprovalDecider::Device { device_id } => format!("device:{device_id}"),
        ApprovalDecider::Timeout => "timeout".to_owned(),
    }
}

/// The decider of a decision sent by `principal`.
fn decider_of(principal: &Principal) -> Result<ApprovalDecider, ErrorBody> {
    match principal {
        Principal::LocalOwner => Ok(ApprovalDecider::LocalOwner),
        Principal::Device { device_id } => Ok(ApprovalDecider::Device {
            device_id: DeviceId::parse(device_id).map_err(|error| {
                internal(format!("the authenticated device ID is malformed: {error}"))
            })?,
        }),
        Principal::Unknown => Err(internal(
            "the request carries no principal the daemon knows".to_owned(),
        )),
    }
}

/// The principal of `principal` as the policy tells principals apart, with
/// a device's grant as its store record holds it.
pub(super) fn policy_principal(
    store: &Store,
    principal: &Principal,
) -> Result<PolicyPrincipal, ErrorBody> {
    match decider_of(principal)? {
        ApprovalDecider::Device { device_id } => {
            let device = store
                .devices()
                .map_err(store_error)?
                .into_iter()
                .find(|device| device.id == device_id);
            Ok(device.as_ref().map_or(
                PolicyPrincipal::Device {
                    holds_terminal_input_grant: false,
                },
                PolicyPrincipal::device,
            ))
        }
        ApprovalDecider::LocalOwner | ApprovalDecider::Timeout => Ok(PolicyPrincipal::LocalOwner),
    }
}

/// The protocol form of a store approval, or [`ErrorCode::Internal`] when
/// what the store keeps for it is not of its shape.
pub(super) fn protocol_approval(approval: &Approval) -> Result<protocol::Approval, ErrorBody> {
    serde_json::from_value(approval.to_value()).map_err(|error| {
        internal(format!(
            "approval {} is not of its shape: {error}",
            approval.id
        ))
    })
}

/// The approval ID `text`; a text that is not one names no approval.
fn parse_approval_id(text: &str) -> Result<ApprovalId, ErrorBody> {
    ApprovalId::parse(text).map_err(|_| {
        ErrorBody::new(
            ErrorCode::UnknownApproval,
            format!("no approval has the ID {text}"),
        )
    })
}

fn unknown_approval(id: &ApprovalId) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::UnknownApproval,
        format!("no approval has the ID {id}"),
    )
}

fn unknown_source(id: &SourceId) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::UnknownSource,
        format!("no source has the ID {id}"),
    )
}

fn unknown_relationship(id: &SourceId, key: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::UnknownRelationship,
        format!("the graph of source {id} holds no relationship with the key {key}"),
    )
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decision_in_the_graph_names_its_decider_and_its_approval() {
        let approval = ApprovalId::mint().unwrap();
        let device = DeviceId::mint().unwrap();
        assert_eq!(
            recorded_by(&ApprovalDecider::LocalOwner, &approval),
            format!("local-owner via {approval}")
        );
        assert_eq!(
            recorded_by(
                &ApprovalDecider::Device {
                    device_id: device.clone()
                },
                &approval
            ),
            format!("device:{device} via {approval}")
        );
        assert!(recorded_by(&ApprovalDecider::LocalOwner, &approval).ends_with(&via(&approval)));
    }

    #[test]
    fn the_decider_is_the_authenticated_principal() {
        let device = DeviceId::mint().unwrap();
        assert_eq!(
            decider_of(&Principal::LocalOwner).unwrap(),
            ApprovalDecider::LocalOwner
        );
        assert_eq!(
            decider_of(&Principal::Device {
                device_id: device.as_str().to_owned()
            })
            .unwrap(),
            ApprovalDecider::Device { device_id: device }
        );
        for refused in [
            Principal::Unknown,
            Principal::Device {
                device_id: "ws_nope".to_owned(),
            },
        ] {
            assert_eq!(
                decider_of(&refused).unwrap_err().code,
                ErrorCode::Internal,
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_reason_is_bounded_and_has_no_control_character() {
        assert!(check_reason("").is_ok());
        assert!(check_reason("every OrderItems.sku value matches a Products.sku value").is_ok());
        assert!(check_reason(&"a".repeat(MAX_CORRECTION_REASON_LEN)).is_ok());
        for refused in [
            "a".repeat(MAX_CORRECTION_REASON_LEN + 1),
            "two\nlines".to_owned(),
            "a\u{1b}[31mred".to_owned(),
        ] {
            assert_eq!(
                check_reason(&refused).unwrap_err().code,
                ErrorCode::InvalidRequest
            );
        }
    }

    #[test]
    fn a_settled_approval_answers_the_same_decision_and_refuses_the_other() {
        let approval = Approval {
            id: ApprovalId::mint().unwrap(),
            workspace_id: crate::id::WorkspaceId::mint().unwrap(),
            session_id: crate::id::SessionId::mint().unwrap(),
            requester: json!({
                "kind": "agent",
                "principal": {"type": "local_owner"},
                "workspace_id": "ws_x",
                "session_id": "ses_x",
                "client": null,
            }),
            block_id: None,
            action_kind: SEMANTIC_CORRECTION.to_owned(),
            action: json!({
                "kind": SEMANTIC_CORRECTION,
                "source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb",
                "relationship_key": "a.b->c.d",
                "verdict": "accepted",
                "reason": null,
            }),
            state: ApprovalState::Denied,
            decided_by: Some(ApprovalDecider::Timeout),
            requested_at: 1,
            expires_at: 2,
            decided_at: Some(2),
        };
        let same = already_settled(approval.clone(), Settlement::Denied).unwrap();
        assert_eq!(same.seq, None);
        assert_eq!(same.approval, protocol_approval(&approval).unwrap());
        let refused = already_settled(approval.clone(), Settlement::Approved).unwrap_err();
        assert_eq!(refused.code, ErrorCode::ApprovalSettled);
        assert_eq!(
            refused.message,
            format!("approval {} was already denied", approval.id)
        );
        assert!(!is_tool_permission(&approval));
    }

    #[test]
    fn a_tool_permission_is_an_approval_of_its_agent_block_and_reads_as_its_action() {
        let block = crate::id::BlockId::mint().unwrap();
        let mut approval = Approval {
            id: ApprovalId::mint().unwrap(),
            workspace_id: crate::id::WorkspaceId::mint().unwrap(),
            session_id: crate::id::SessionId::mint().unwrap(),
            requester: json!({
                "kind": "agent",
                "principal": {"type": "local_owner"},
                "workspace_id": "ws_x",
                "session_id": "ses_x",
                "client": null,
            }),
            block_id: Some(block.clone()),
            action_kind: CLAUDE_CODE_TOOL.to_owned(),
            action: json!({
                "kind": CLAUDE_CODE_TOOL,
                "tool": "Bash",
                "input": {"text": "{\"command\":\"ls\"}", "truncated": false},
                "block_id": block.as_str(),
            }),
            state: ApprovalState::Approved,
            decided_by: Some(ApprovalDecider::LocalOwner),
            requested_at: 1,
            expires_at: 2,
            decided_at: Some(2),
        };
        assert!(is_tool_permission(&approval));
        let wire = protocol_approval(&approval).unwrap();
        assert_eq!(wire.block_id.as_deref(), Some(block.as_str()));
        let ApprovalAction::ClaudeCodeTool {
            tool,
            input,
            block_id,
        } = wire.action
        else {
            panic!("not a tool permission: {:?}", wire.action);
        };
        assert_eq!((tool.as_str(), block_id.as_str()), ("Bash", block.as_str()));
        assert_eq!(input.text, "{\"command\":\"ls\"}");
        // A repeated approval answers it as it stands, and a denial after it
        // is refused, as for every action.
        assert_eq!(
            already_settled(approval.clone(), Settlement::Approved)
                .unwrap()
                .seq,
            None
        );
        assert_eq!(
            already_settled(approval.clone(), Settlement::Denied)
                .unwrap_err()
                .code,
            ErrorCode::ApprovalSettled
        );
        // An approval of the action without a block is no tool permission.
        approval.block_id = None;
        assert!(!is_tool_permission(&approval));
    }
}
