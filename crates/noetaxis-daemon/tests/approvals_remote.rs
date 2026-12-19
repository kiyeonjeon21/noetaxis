//! Approvals decided from an enrolled device over the TLS remote listener of
//! a real `noetaxisd run`: a device lists a pending approval and answers it
//! with its credential, and the daemon records the device as the decider, in
//! the approval and in the graph decision, whatever the body says; a revoked
//! device's decision is refused with `device_revoked` before any route runs,
//! and the approval, the event log and the graph stay as they were, also
//! after a restart.
//!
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
    ApprovalDecider, ApprovalState, DecideApprovalResponse, ErrorCode, EventType,
    ListApprovalsResponse, ShowApprovalResponse,
};
use serde_json::json;

use approval_support::{DECLARED, INFERRED, Workbench, decision};
use daemon_support::{Client, Daemon, websocket_handshake};
use remote_support::{Device, Follower, RemoteDaemon};
use scratch_support::Scratch;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-approvals-remote", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `noetaxisd device revoke <device>` on `state_dir`, beside the daemon.
fn revoke(state_dir: &Path, device: &Device) {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(["device", "revoke", &device.id])
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("ok {}\n", device.id)
    );
}

#[test]
fn a_device_decides_an_approval_and_is_recorded_as_the_decider() {
    let dir = scratch("device-decides");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let mut bench = Workbench::open(&remote.daemon, &state_dir, &dir, "device-decides");
    let device = remote.enrolled("phone");
    let workspace_id = bench.workspace_id.clone();
    let after = bench.last_seq();
    let (mut on_device, _) = remote.follow(&device, &workspace_id, after);
    let (mut local_follower, _) = Follower::local(&remote.daemon, &workspace_id, after);

    let proposed = bench.propose("propose", INFERRED, "accepted");
    let id = proposed.approval.id.clone();
    assert_eq!(on_device.event().event_type, EventType::ApprovalRequested);
    assert_eq!(
        local_follower.event().event_type,
        EventType::ApprovalRequested
    );

    // The device sees it pending, as the local client does, and approves it.
    let mut phone = remote.connect(Some(&device.authorization()));
    let pending: ListApprovalsResponse = phone
        .get(&local::pending_approvals_uri(&workspace_id))
        .json();
    assert_eq!(pending.approvals, vec![proposed.approval.clone()]);
    let decided: DecideApprovalResponse = phone
        .post(
            &local::decide_approval_path(&id),
            None,
            &decision("approve"),
        )
        .json();
    let by_device = Some(ApprovalDecider::Device {
        device_id: device.id.clone(),
    });
    assert_eq!(decided.approval.state, ApprovalState::Approved);
    assert_eq!(decided.approval.decided_by, by_device);
    assert_eq!(decided.seq, Some(proposed.seq + 1));
    let approved = on_device.event();
    assert_eq!(approved.event_type, EventType::ApprovalApproved);
    assert_eq!(Some(approved.seq), decided.seq);
    assert_eq!(local_follower.event(), approved);
    assert_eq!(bench.approval(&id), decided.approval);

    // The graph names the device and the approval as who decided.
    let recorded_by = format!("device:{} via {id}", device.id);
    let state = bench.graph_state();
    assert_eq!(
        state.decisions,
        vec![(
            INFERRED.to_owned(),
            "accepted".to_owned(),
            recorded_by.clone()
        )]
    );
    let item = state
        .knowledge
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == INFERRED)
        .unwrap();
    assert_eq!(item["decided_by"], recorded_by.as_str());

    // A body that names another decider does not change who decided.
    let other = bench.propose("propose-other", DECLARED, "rejected");
    let denied: DecideApprovalResponse = phone
        .post(
            &local::decide_approval_path(&other.approval.id),
            None,
            &json!({
                "decision": "deny",
                "decided_by": {"kind": "local_owner"},
                "device_id": "dev_7zzzzzzzzzzzzzzzzzzzzzzzzz",
            })
            .to_string(),
        )
        .json();
    assert_eq!(denied.approval.state, ApprovalState::Denied);
    assert_eq!(denied.approval.decided_by, by_device);
    let shown: ShowApprovalResponse = phone.get(&local::approval_path(&other.approval.id)).json();
    assert_eq!(shown.approval, denied.approval);
    assert_eq!(bench.graph_state(), state);
}

#[test]
fn a_revoked_device_cannot_decide_and_the_approval_is_unchanged() {
    let dir = scratch("revoked");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let mut bench = Workbench::open(&remote.daemon, &state_dir, &dir, "revoked");
    let device = remote.enrolled("phone");
    let mut phone = remote.connect(Some(&device.authorization()));
    let workspace_id = bench.workspace_id.clone();

    let proposed = bench.propose("propose", INFERRED, "accepted");
    let id = proposed.approval.id.clone();
    // The device could read it before it was revoked.
    let pending: ListApprovalsResponse = phone
        .get(&local::pending_approvals_uri(&workspace_id))
        .json();
    assert_eq!(pending.approvals, vec![proposed.approval.clone()]);

    revoke(&state_dir, &device);
    let seq = bench.last_seq();
    let before = bench.graph_state();
    for verdict in ["approve", "deny"] {
        for client in [
            &mut phone,
            &mut remote.connect(Some(&device.authorization())),
        ] {
            let refused = client
                .post(&local::decide_approval_path(&id), None, &decision(verdict))
                .error(401);
            assert_eq!(refused.code, ErrorCode::DeviceRevoked, "{verdict}");
        }
    }
    let proposal = phone
        .post(
            &local::correction_proposals_path(&bench.session_id),
            Some("revoked-proposal"),
            &json!({
                "source_id": bench.source_id,
                "relationship_key": DECLARED,
                "verdict": "accepted",
            })
            .to_string(),
        )
        .error(401);
    assert_eq!(proposal.code, ErrorCode::DeviceRevoked);
    assert_eq!(
        phone.get(&local::approval_path(&id)).error(401).code,
        ErrorCode::DeviceRevoked
    );

    // The approval, the event log and the graph are as they were.
    assert_eq!(bench.approval(&id), proposed.approval);
    assert_eq!(bench.approvals(false), vec![proposed.approval.clone()]);
    assert_eq!(bench.last_seq(), seq);
    assert_eq!(bench.graph_state(), before);

    // Nor does the revoked device follow the workspace, on either listener.
    let events = local::events_path(&workspace_id);
    let upgrade = remote.handshake(&events, Some(&device.authorization()));
    assert_eq!(upgrade.status, 401);
    assert!(upgrade.body.contains("device_revoked"), "{}", upgrade.body);
    assert_eq!(
        Client::connect(remote.daemon.address(), Some(&device.authorization()))
            .upgrade(&events)
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        websocket_handshake(
            remote.daemon.address(),
            &events,
            Some(&bearer(remote.daemon.token()))
        )
        .status,
        101
    );

    // The local owner still decides it.
    let decided: DecideApprovalResponse = bench
        .client
        .post(&local::decide_approval_path(&id), None, &decision("deny"))
        .json();
    assert_eq!(
        decided.approval.decided_by,
        Some(ApprovalDecider::LocalOwner)
    );
    assert_eq!(decided.seq, Some(seq + 1));
    assert_eq!(bench.graph_state(), before);

    let readiness = remote.daemon.readiness().to_owned();
    let stopped = remote.daemon.stop();
    assert!(
        stopped.stdout.ends_with(&format!("{readiness}\n")),
        "{}",
        stopped.stdout
    );
    assert!(
        !stopped.stderr.contains(&device.secret),
        "{}",
        stopped.stderr
    );

    // Restarted, the store holds the local owner's decision and nothing of
    // the device's refused ones.
    let daemon = Daemon::start(&state_dir);
    let mut bench = Workbench {
        client: daemon.client(),
        ..bench
    };
    assert_eq!(bench.approvals(false), vec![decided.approval]);
    assert_eq!(bench.last_seq(), seq + 1);
}
