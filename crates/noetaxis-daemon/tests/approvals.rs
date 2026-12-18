//! Semantic correction proposals and their approvals against a real
//! `noetaxisd run` over real sockets, sent directly by protocol clients:
//! a proposal creates a pending approval attributed to the authenticated
//! principal, with one `approval.requested` event, and writes nothing to the
//! source's graph; an approval is decided through the core's
//! `GraphStore::decide` with the decider recorded, and a denial leaves the
//! graph unchanged; the same decision repeated answers the same record with
//! no event, and the other one is refused with `approval_settled`; an
//! approval no one answers is denied by its timeout, set with `noetaxisd
//! workspace approvals set`; a proposal on a foreign, undiscovered or
//! unknown target is refused before any approval exists; approval events
//! reach every attached client, on both listeners; no record, event or log
//! line holds a secret; and the approval policy is read, never written,
//! through the protocol.
//!
//! The state of a source's graph is compared before and after through the
//! daemon's verified knowledge and schema reads and the decisions of its
//! graph file, read with the core's `GraphStore`.
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on ports the operating system chose.
//! Every wait is for an event, a response or an exit, never for a fixed
//! time.

mod daemon_support;

#[path = "daemon_support/approvals.rs"]
mod approval_support;

#[path = "daemon_support/remote.rs"]
mod remote_support;

mod scratch_support;

use std::fs;
use std::path::Path;
use std::process::Command;

use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    Approval, ApprovalAction, ApprovalDecider, ApprovalState, Attribution, CorrectionVerdict,
    DecideApprovalResponse, ErrorCode, Event, EventType, ListApprovalsResponse,
    MAX_CORRECTION_REASON_LEN, Principal, ProposeCorrectionResponse, ReportedClient,
    ShowApprovalPolicyResponse,
};
use serde_json::{Value, json};

use approval_support::{DECLARED, GraphState, INFERRED, Workbench, decision};
use daemon_support::{Client, Daemon, Reply, websocket_handshake};
use remote_support::{Follower, RemoteDaemon};
use scratch_support::Scratch;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-approvals", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `noetaxisd workspace approvals <args>` on `state_dir`, beside the daemon;
/// answers its one line.
fn approvals_command(state_dir: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(["workspace", "approvals"])
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Sends `decision` on the approval `approval_id` through `client`.
fn decide(client: &mut Client, approval_id: &str, verdict: &str) -> Reply {
    client.post(
        &local::decide_approval_path(approval_id),
        None,
        &decision(verdict),
    )
}

/// Every event of the workspace `workspace_id` of `daemon` about the
/// approval `approval_id`, replayed from the start of its event log.
fn approval_events(daemon: &Daemon, workspace_id: &str, approval_id: &str) -> Vec<Event> {
    let (mut follower, subscribed) = Follower::local(daemon, workspace_id, 0);
    (0..subscribed.latest_seq)
        .map(|_| follower.event())
        .filter(|event| event.subject_id == approval_id)
        .collect()
}

fn types(events: &[Event]) -> Vec<EventType> {
    events
        .iter()
        .map(|event| event.event_type.clone())
        .collect()
}

/// The approval an approval event carries.
fn carried(event: &Event) -> Approval {
    serde_json::from_value(event.payload["approval"].clone()).unwrap()
}

/// The verified knowledge item labeled `label`, if there is one.
fn knowledge_item<'a>(state: &'a GraphState, label: &str) -> Option<&'a Value> {
    state
        .knowledge
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == label)
}

#[test]
fn a_proposal_creates_a_pending_approval_and_writes_nothing_to_the_graph() {
    let dir = scratch("proposal");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "proposal");
    let before = bench.graph_state();
    assert!(before.decisions.is_empty(), "{before:?}");
    assert!(knowledge_item(&before, INFERRED).is_none(), "{before:?}");
    let seq = bench.last_seq();

    let reason = "every Shipments.order_id value matches an Orders.id value";
    let body = json!({
        "source_id": bench.source_id,
        "relationship_key": INFERRED,
        "verdict": "accepted",
        "reason": reason,
        "client": {"name": "claude-code", "version": "2.1.0"},
    });
    let proposed: ProposeCorrectionResponse = bench.send_proposal("propose", &body).json();
    let approval = &proposed.approval;
    assert_eq!(proposed.seq, seq + 1);
    assert!(approval.id.starts_with("apr_"), "{approval:?}");
    assert_eq!(approval.workspace_id, bench.workspace_id);
    assert_eq!(approval.session_id, bench.session_id);
    assert_eq!(
        approval.requester,
        Attribution {
            kind: "agent".to_owned(),
            principal: Principal::LocalOwner,
            workspace_id: bench.workspace_id.clone(),
            session_id: bench.session_id.clone(),
            client: Some(ReportedClient {
                name: "claude-code".to_owned(),
                version: "2.1.0".to_owned(),
                reported_by: "client".to_owned(),
            }),
        }
    );
    assert_eq!(approval.block_id, None);
    assert_eq!(
        approval.action,
        ApprovalAction::SemanticCorrection {
            source_id: bench.source_id.clone(),
            relationship_key: INFERRED.to_owned(),
            verdict: CorrectionVerdict::Accepted,
            reason: Some(reason.to_owned()),
        }
    );
    assert_eq!(approval.state, ApprovalState::Pending);
    assert_eq!(approval.decided_by, None);
    assert_eq!(approval.decided_at, None);
    // The default policy: five minutes.
    assert_eq!(approval.expires_at - approval.requested_at, 300_000);

    assert_eq!(bench.approvals(true), vec![approval.clone()]);
    assert_eq!(bench.approvals(false), vec![approval.clone()]);
    assert_eq!(bench.approval(&approval.id), *approval);
    let events = approval_events(&daemon, &bench.workspace_id, &approval.id);
    assert_eq!(types(&events), vec![EventType::ApprovalRequested]);
    assert_eq!(events[0].seq, proposed.seq);
    assert_eq!(carried(&events[0]), *approval);
    assert_eq!(bench.graph_state(), before);

    // A retry of the key answers the first response and creates nothing;
    // the key with another body is refused.
    let replayed: ProposeCorrectionResponse = bench.send_proposal("propose", &body).json();
    assert_eq!(replayed, proposed);
    let mut other = body.clone();
    other["verdict"] = json!("rejected");
    assert_eq!(
        bench.send_proposal("propose", &other).error(409).code,
        ErrorCode::IdempotencyKeyReused
    );
    let unkeyed = bench
        .client
        .post(
            &local::correction_proposals_path(&bench.session_id),
            None,
            &body.to_string(),
        )
        .error(400);
    assert_eq!(unkeyed.code, ErrorCode::MissingIdempotencyKey);
    assert_eq!(bench.last_seq(), proposed.seq);
    assert_eq!(bench.approvals(false), vec![approval.clone()]);
    assert_eq!(bench.graph_state(), before);
}

#[test]
fn an_approved_proposal_is_decided_through_the_graph_store_with_the_decider_recorded() {
    let dir = scratch("approved");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "approved");
    let before = bench.graph_state();

    let proposed = bench.propose("propose", INFERRED, "accepted");
    let id = proposed.approval.id.clone();
    let decided: DecideApprovalResponse = decide(&mut bench.client, &id, "approve").json();
    assert_eq!(decided.seq, Some(proposed.seq + 1));
    let approval = &decided.approval;
    assert_eq!(approval.state, ApprovalState::Approved);
    assert_eq!(approval.decided_by, Some(ApprovalDecider::LocalOwner));
    let decided_at = approval.decided_at.unwrap();
    assert!(
        (approval.requested_at..approval.expires_at).contains(&decided_at),
        "{approval:?}"
    );
    assert_eq!(
        Approval {
            state: ApprovalState::Pending,
            decided_by: None,
            decided_at: None,
            ..approval.clone()
        },
        proposed.approval
    );
    assert_eq!(bench.approval(&id), *approval);
    assert!(bench.approvals(true).is_empty());

    // One decision, through the graph's decision path, recorded by the
    // decider and the approval; the schema is as it was.
    let recorded_by = format!("local-owner via {id}");
    let after = bench.graph_state();
    assert_eq!(
        after.decisions,
        vec![(
            INFERRED.to_owned(),
            "accepted".to_owned(),
            recorded_by.clone()
        )]
    );
    let item = knowledge_item(&after, INFERRED).unwrap();
    assert_eq!(item["status"], "approved");
    assert_eq!(item["decision"], "accepted");
    assert_eq!(item["decided_by"], recorded_by.as_str());
    assert_eq!(after.schema, before.schema);

    let events = approval_events(&daemon, &bench.workspace_id, &id);
    assert_eq!(
        types(&events),
        vec![EventType::ApprovalRequested, EventType::ApprovalApproved]
    );
    assert_eq!(events[1].seq, proposed.seq + 1);
    assert_eq!(carried(&events[1]), *approval);

    // A rejected verdict is recorded the same way.
    let rejected = bench.propose("propose-rejected", DECLARED, "rejected");
    let other = rejected.approval.id;
    let decided: DecideApprovalResponse = decide(&mut bench.client, &other, "approve").json();
    assert_eq!(decided.approval.state, ApprovalState::Approved);
    assert_eq!(
        bench.graph_state().decisions,
        vec![
            (INFERRED.to_owned(), "accepted".to_owned(), recorded_by),
            (
                DECLARED.to_owned(),
                "rejected".to_owned(),
                format!("local-owner via {other}")
            ),
        ]
    );
}

#[test]
fn a_denied_proposal_leaves_the_graph_unchanged() {
    let dir = scratch("denied");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "denied");
    let before = bench.graph_state();

    let proposed = bench.propose("propose", INFERRED, "rejected");
    let id = proposed.approval.id.clone();
    let decided: DecideApprovalResponse = decide(&mut bench.client, &id, "deny").json();
    assert_eq!(decided.seq, Some(proposed.seq + 1));
    assert_eq!(decided.approval.state, ApprovalState::Denied);
    assert_eq!(
        decided.approval.decided_by,
        Some(ApprovalDecider::LocalOwner)
    );
    assert!(decided.approval.decided_at.is_some());

    assert_eq!(bench.graph_state(), before);
    assert!(bench.approvals(true).is_empty());
    assert_eq!(bench.approvals(false), vec![decided.approval.clone()]);
    let events = approval_events(&daemon, &bench.workspace_id, &id);
    assert_eq!(
        types(&events),
        vec![EventType::ApprovalRequested, EventType::ApprovalDenied]
    );
    assert_eq!(carried(&events[1]), decided.approval);
}

#[test]
fn repeating_the_same_decision_answers_the_same_record_and_adds_no_event() {
    let dir = scratch("repeat");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "repeat");

    for (key, relationship, verdict) in [
        ("deny-twice", INFERRED, "deny"),
        ("approve-twice", DECLARED, "approve"),
    ] {
        let proposed = bench.propose(key, relationship, "accepted");
        let id = proposed.approval.id;
        let first: DecideApprovalResponse = decide(&mut bench.client, &id, verdict).json();
        assert_eq!(first.seq, Some(proposed.seq + 1), "{verdict}");
        let seq = bench.last_seq();
        let graph = bench.graph_state();

        for _ in 0..2 {
            let again: DecideApprovalResponse = decide(&mut bench.client, &id, verdict).json();
            assert_eq!(again.approval, first.approval, "{verdict}");
            assert_eq!(again.seq, None, "{verdict}");
        }
        assert_eq!(bench.last_seq(), seq, "{verdict}");
        assert_eq!(bench.graph_state(), graph, "{verdict}");
        assert_eq!(bench.approval(&id), first.approval, "{verdict}");
        assert_eq!(
            approval_events(&daemon, &bench.workspace_id, &id).len(),
            2,
            "{verdict}"
        );
    }
    // The approved one was decided in the graph once.
    assert_eq!(bench.graph_state().decisions.len(), 1);
}

#[test]
fn a_different_second_decision_is_refused_and_changes_nothing() {
    let dir = scratch("conflict");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "conflict");

    for (key, relationship, first, second, settled) in [
        ("approve-then-deny", INFERRED, "approve", "deny", "approved"),
        ("deny-then-approve", DECLARED, "deny", "approve", "denied"),
    ] {
        let proposed = bench.propose(key, relationship, "accepted");
        let id = proposed.approval.id;
        let decided: DecideApprovalResponse = decide(&mut bench.client, &id, first).json();
        let seq = bench.last_seq();
        let graph = bench.graph_state();

        let refused = decide(&mut bench.client, &id, second).error(409);
        assert_eq!(refused.code, ErrorCode::ApprovalSettled);
        assert_eq!(
            refused.message,
            format!("approval {id} was already {settled}")
        );
        assert_eq!(bench.approval(&id), decided.approval, "{first}");
        assert_eq!(bench.last_seq(), seq, "{first}");
        assert_eq!(bench.graph_state(), graph, "{first}");
        assert_eq!(
            approval_events(&daemon, &bench.workspace_id, &id).len(),
            2,
            "{first}"
        );
    }
    // Only the approved one reached the graph; the refused approve did not.
    let decisions = bench.graph_state().decisions;
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].0, INFERRED);

    // A decision on an approval that does not exist, or without a known
    // decision, is refused.
    assert_eq!(
        decide(&mut bench.client, "apr_7zzzzzzzzzzzzzzzzzzzzzzzzz", "deny")
            .error(404)
            .code,
        ErrorCode::UnknownApproval
    );
    assert_eq!(
        decide(&mut bench.client, &bench.session_id, "deny")
            .error(404)
            .code,
        ErrorCode::UnknownApproval
    );
    let proposed = bench.propose("maybe", INFERRED, "rejected");
    let unknown = bench
        .client
        .post(
            &local::decide_approval_path(&proposed.approval.id),
            None,
            &json!({ "decision": "maybe" }).to_string(),
        )
        .error(400);
    assert_eq!(unknown.code, ErrorCode::InvalidRequest);
    assert_eq!(bench.approval(&proposed.approval.id), proposed.approval);
}

#[test]
fn an_unanswered_approval_is_denied_by_timeout_and_the_graph_is_unchanged() {
    let dir = scratch("timeout");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "timeout");
    let workspace_id = bench.workspace_id.clone();
    assert_eq!(
        approvals_command(&state_dir, &["set", &workspace_id, "--timeout-ms", "300"]),
        format!(
            "approvals {workspace_id} origin=workspace timeout_ms=300 claude_code_tools=none\n"
        )
    );
    let before = bench.graph_state();
    let (mut follower, _) = Follower::local(&daemon, &workspace_id, bench.last_seq());

    let proposed = bench.propose("propose", INFERRED, "accepted");
    let id = proposed.approval.id.clone();
    assert_eq!(
        proposed.approval.expires_at - proposed.approval.requested_at,
        300
    );
    let requested = follower.event();
    assert_eq!(requested.event_type, EventType::ApprovalRequested);
    assert_eq!(requested.subject_id, id);

    // No one answers: the timeout denies it.
    let denied = follower.event();
    assert_eq!(denied.event_type, EventType::ApprovalDenied);
    assert_eq!(denied.subject_id, id);
    assert_eq!(denied.seq, proposed.seq + 1);
    let approval = carried(&denied);
    assert_eq!(approval.state, ApprovalState::Denied);
    assert_eq!(approval.decided_by, Some(ApprovalDecider::Timeout));
    assert!(
        approval.decided_at.unwrap() >= approval.expires_at,
        "{approval:?}"
    );
    assert_eq!(bench.approval(&id), approval);
    assert!(bench.approvals(true).is_empty());
    let events = approval_events(&daemon, &workspace_id, &id);
    assert_eq!(
        types(&events),
        vec![EventType::ApprovalRequested, EventType::ApprovalDenied]
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == EventType::ApprovalDenied)
            .count(),
        1
    );
    assert_eq!(bench.graph_state(), before);

    // A decision that comes too late finds it denied: a deny is the same
    // decision, an approve is refused, and neither writes anything.
    let late: DecideApprovalResponse = decide(&mut bench.client, &id, "deny").json();
    assert_eq!(late.approval, approval);
    assert_eq!(late.seq, None);
    assert_eq!(
        decide(&mut bench.client, &id, "approve").error(409).code,
        ErrorCode::ApprovalSettled
    );
    assert_eq!(bench.last_seq(), denied.seq);
    assert_eq!(bench.graph_state(), before);
    assert_eq!(approval_events(&daemon, &workspace_id, &id).len(), 2);
}

#[test]
fn proposals_naming_a_foreign_undiscovered_or_unknown_target_are_refused_before_any_approval() {
    let dir = scratch("refused");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench::open(&daemon, &state_dir, &dir, "home");
    let mut away = Workbench::open(&daemon, &state_dir, &dir, "away");

    // A source of the workspace that was never discovered.
    let undiscovered: noetaxis_protocol::RegisterSourceResponse = bench
        .client
        .post(
            &local::sources_path(&bench.workspace_id),
            Some("register-undiscovered"),
            &json!({
                "name": "raw",
                "kind": "sqlite",
                "location": dir.join("home.db").to_str().unwrap(),
            })
            .to_string(),
        )
        .json();
    let undiscovered = undiscovered.source.id;
    // A closed session of the workspace.
    let closed: noetaxis_protocol::CreateSessionResponse = bench
        .client
        .post(
            &local::sessions_path(&bench.workspace_id),
            Some("session-closed"),
            "{}",
        )
        .json();
    let closed = closed.session.id;
    bench
        .client
        .post(&local::close_session_path(&closed), Some("close"), "")
        .json::<Value>();

    let seq = bench.last_seq();
    let away_seq = away.last_seq();
    let before = bench.graph_state();
    let away_before = away.graph_state();
    let target = |source_id: &str, key: &str| json!({ "source_id": source_id, "relationship_key": key, "verdict": "accepted" });
    let mut cases = vec![
        (
            "foreign source",
            target(&away.source_id, INFERRED),
            404,
            ErrorCode::UnknownSource,
        ),
        (
            "malformed source",
            target(&bench.session_id, INFERRED),
            404,
            ErrorCode::UnknownSource,
        ),
        (
            "undiscovered source",
            target(&undiscovered, INFERRED),
            409,
            ErrorCode::SourceNotDiscovered,
        ),
        (
            "unknown relationship",
            target(&bench.source_id, "OrderItems.sku->Warehouses.sku"),
            404,
            ErrorCode::UnknownRelationship,
        ),
        (
            "a table, not a relationship",
            target(&bench.source_id, "Orders"),
            404,
            ErrorCode::UnknownRelationship,
        ),
    ];
    for (case, reason) in [
        ("long reason", "a".repeat(MAX_CORRECTION_REASON_LEN + 1)),
        ("control character", "one\u{7}bell".to_owned()),
    ] {
        let mut body = target(&bench.source_id, INFERRED);
        body["reason"] = json!(reason);
        cases.push((case, body, 400, ErrorCode::InvalidRequest));
    }
    let mut unknown_verdict = target(&bench.source_id, INFERRED);
    unknown_verdict["verdict"] = json!("maybe");
    cases.push((
        "unknown verdict",
        unknown_verdict,
        400,
        ErrorCode::InvalidRequest,
    ));
    let mut bad_label = target(&bench.source_id, INFERRED);
    bad_label["client"] = json!({ "name": "", "version": "1" });
    cases.push(("bad label", bad_label, 400, ErrorCode::InvalidRequest));

    for (case, body, status, code) in &cases {
        let refused = bench
            .send_proposal(&case.replace(' ', "-"), body)
            .error(*status);
        assert_eq!(refused.code, *code, "{case}: {refused:?}");
    }
    let valid = target(&bench.source_id, INFERRED);
    let closed_refusal = bench
        .client
        .post(
            &local::correction_proposals_path(&closed),
            Some("closed"),
            &valid.to_string(),
        )
        .error(409);
    assert_eq!(closed_refusal.code, ErrorCode::SessionClosed);
    let unknown_session = bench
        .client
        .post(
            &local::correction_proposals_path(&bench.workspace_id),
            Some("unknown-session"),
            &valid.to_string(),
        )
        .error(404);
    assert_eq!(unknown_session.code, ErrorCode::UnknownSession);

    // Nothing was written, in either workspace or either graph.
    assert!(bench.approvals(false).is_empty());
    assert!(away.approvals(false).is_empty());
    assert_eq!(bench.last_seq(), seq);
    assert_eq!(away.last_seq(), away_seq);
    assert_eq!(bench.graph_state(), before);
    assert_eq!(away.graph_state(), away_before);

    // A refused request keeps no key: the same key with a valid body
    // proposes.
    let proposed: ProposeCorrectionResponse = bench.send_proposal("foreign-source", &valid).json();
    assert_eq!(proposed.seq, seq + 1);
}

#[test]
fn approval_events_reach_every_attached_client() {
    let dir = scratch("events");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let mut bench = Workbench::open(&remote.daemon, &state_dir, &dir, "events");
    let device = remote.enrolled("phone");
    let workspace_id = bench.workspace_id.clone();
    let after = bench.last_seq();
    let (mut first, _) = Follower::local(&remote.daemon, &workspace_id, after);
    let (mut second, _) = Follower::local(&remote.daemon, &workspace_id, after);
    let (mut on_device, _) = remote.follow(&device, &workspace_id, after);

    let proposed = bench.propose("propose", INFERRED, "accepted");
    let requested = first.event();
    assert_eq!(requested.event_type, EventType::ApprovalRequested);
    assert_eq!(requested.seq, proposed.seq);
    assert_eq!(carried(&requested), proposed.approval);
    assert_eq!(second.event(), requested);
    assert_eq!(on_device.event(), requested);

    // The device answers it; every client sees the decision.
    let decided: DecideApprovalResponse = remote
        .connect(Some(&device.authorization()))
        .post(
            &local::decide_approval_path(&proposed.approval.id),
            None,
            &decision("approve"),
        )
        .json();
    let approved = on_device.event();
    assert_eq!(approved.event_type, EventType::ApprovalApproved);
    assert_eq!(Some(approved.seq), decided.seq);
    assert_eq!(carried(&approved), decided.approval);
    assert_eq!(first.event(), approved);
    assert_eq!(second.event(), approved);

    // A client without a credential is not attached; one with it is.
    let events = local::events_path(&workspace_id);
    assert_eq!(
        Client::connect(remote.daemon.address(), None)
            .upgrade(&events)
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(remote.handshake(&events, None).status, 401);
    assert_eq!(
        websocket_handshake(
            remote.daemon.address(),
            &events,
            Some(&bearer(remote.daemon.token()))
        )
        .status,
        101
    );
}

#[test]
fn no_secret_appears_in_an_approval_record_or_event() {
    let dir = scratch("secrets");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |command| {
        command.env("NOETAXIS_LOG_LEVEL", "info");
    });
    let mut bench = Workbench::open(&remote.daemon, &state_dir, &dir, "secrets");
    let device = remote.enrolled("phone");
    let token = remote.daemon.token().to_owned();
    let mut phone = remote.connect(Some(&device.authorization()));

    // The device proposes and the local owner approves; the local owner
    // proposes and the device denies.
    let by_device: ProposeCorrectionResponse = phone
        .post(
            &local::correction_proposals_path(&bench.session_id),
            Some("device-proposal"),
            &json!({
                "source_id": bench.source_id,
                "relationship_key": INFERRED,
                "verdict": "accepted",
                "reason": "the values match",
                "client": {"name": "claude-code", "version": "2.1.0"},
            })
            .to_string(),
        )
        .json();
    assert_eq!(
        by_device.approval.requester.principal,
        Principal::Device {
            device_id: device.id.clone()
        }
    );
    decide(&mut bench.client, &by_device.approval.id, "approve").json::<DecideApprovalResponse>();
    let by_owner = bench.propose("owner-proposal", DECLARED, "rejected");
    let denied: DecideApprovalResponse = phone
        .post(
            &local::decide_approval_path(&by_owner.approval.id),
            None,
            &decision("deny"),
        )
        .json();
    assert_eq!(
        denied.approval.decided_by,
        Some(ApprovalDecider::Device {
            device_id: device.id.clone()
        })
    );

    let listed = bench
        .client
        .get(&local::approvals_path(&bench.workspace_id))
        .body;
    let listed_remotely = phone.get(&local::approvals_path(&bench.workspace_id)).body;
    let mut texts = vec![listed, listed_remotely];
    for approval in [&by_device.approval.id, &by_owner.approval.id] {
        texts.extend(
            approval_events(&remote.daemon, &bench.workspace_id, approval)
                .iter()
                .map(|event| serde_json::to_string(event).unwrap()),
        );
    }
    texts.extend(
        bench
            .graph_state()
            .decisions
            .into_iter()
            .map(|(_, _, recorded_by)| recorded_by),
    );
    let parsed: ListApprovalsResponse = serde_json::from_str(&texts[0]).unwrap();
    assert_eq!(parsed.approvals.len(), 2);
    for text in &texts {
        assert!(!text.contains(&token), "{text}");
        assert!(!text.contains(&device.secret), "{text}");
    }

    let readiness = remote.daemon.readiness().to_owned();
    let stopped = remote.daemon.stop();
    assert!(
        stopped.stdout.ends_with(&format!("{readiness}\n")),
        "{}",
        stopped.stdout
    );
    assert!(
        stopped.stderr.contains("approval requested"),
        "{}",
        stopped.stderr
    );
    assert!(!stopped.stderr.contains(&token), "{}", stopped.stderr);
    assert!(
        !stopped.stderr.contains(&device.secret),
        "{}",
        stopped.stderr
    );
}

#[test]
fn the_approval_policy_is_read_and_never_written_by_the_protocol() {
    let dir = scratch("policy");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let mut bench = Workbench::open(&remote.daemon, &state_dir, &dir, "policy");
    let device = remote.enrolled("phone");
    let mut phone = remote.connect(Some(&device.authorization()));
    let workspace_id = bench.workspace_id.clone();
    let path = local::approval_policy_path(&workspace_id);
    let default = json!({
        "workspace_id": workspace_id,
        "policy": {"timeout_ms": 300_000, "claude_code_allowed_tools": []},
        "is_default": true,
    });
    let shown: Value = bench.client.get(&path).json();
    assert_eq!(shown, default);
    let shown_remotely: Value = phone.get(&path).json();
    assert_eq!(shown_remotely, default);

    // No method of either listener writes it.
    let wider = json!({"timeout_ms": 86_400_000, "claude_code_allowed_tools": ["Bash"]});
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let refused = bench
            .client
            .send(
                method,
                &path,
                &[("idempotency-key", "write-policy")],
                Some(&wider.to_string()),
            )
            .error(404);
        assert_eq!(refused.code, ErrorCode::NotFound, "{method}");
    }
    assert_eq!(
        phone
            .post(&path, Some("write-policy"), &wider.to_string())
            .error(404)
            .code,
        ErrorCode::NotFound
    );
    let still: Value = bench.client.get(&path).json();
    assert_eq!(still, default);
    assert_eq!(
        approvals_command(&state_dir, &["show", &workspace_id]),
        format!(
            "approvals {workspace_id} origin=default timeout_ms=300000 claude_code_tools=none\n"
        )
    );

    // The administrative command sets it, and the next proposal waits for
    // its timeout.
    approvals_command(
        &state_dir,
        &[
            "set",
            &workspace_id,
            "--timeout-ms",
            "60000",
            "--allow-tool",
            "Read",
            "--allow-tool",
            "Grep",
        ],
    );
    let set: ShowApprovalPolicyResponse = phone.get(&path).json();
    assert!(!set.is_default);
    assert_eq!(set.policy.timeout_ms, 60_000);
    assert_eq!(set.policy.claude_code_allowed_tools, vec!["Read", "Grep"]);
    let proposed = bench.propose("propose", INFERRED, "accepted");
    assert_eq!(
        proposed.approval.expires_at - proposed.approval.requested_at,
        60_000
    );

    approvals_command(&state_dir, &["reset", &workspace_id]);
    let reset: Value = bench.client.get(&path).json();
    assert_eq!(reset, default);
    assert_eq!(
        bench
            .client
            .get(&local::approval_policy_path("ws_nope"))
            .error(404)
            .code,
        ErrorCode::UnknownWorkspace
    );
}
