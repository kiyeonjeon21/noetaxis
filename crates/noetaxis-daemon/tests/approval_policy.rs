//! The approval rules decided on what the store records: the terminal input
//! of an enrolled device is denied without a grant, allowed with one, and
//! denied again once the grant is revoked or the device is revoked, with the
//! principal built from the device's store record each time; the local
//! owner's is allowed; a semantic correction needs an approval and a Claude
//! Code tool is allowed only when the workspace's stored allow list names
//! it, under the default policy and under one an administrator set.
//!
//! Every state directory lives in its own directory under
//! `CARGO_TARGET_TMPDIR`.

mod scratch_support;

use std::time::Duration;

use noetaxis_daemon::id::DeviceId;
use noetaxis_daemon::policy::{ActionKind, ApprovalPolicy, Outcome, PolicyPrincipal};
use noetaxis_daemon::store::{Device, Store};

use scratch_support::Scratch;

/// A fresh state directory for one test, under the target tmp dir, that no
/// other test or run uses; it does not exist yet.
fn scratch(test: &str) -> Scratch {
    scratch_support::scratch("noetaxis-daemon-approval-policy", test)
}

/// A lifetime no test outlives.
const HOUR: Duration = Duration::from_secs(3600);

fn enroll(store: &Store, name: &str) -> DeviceId {
    let issued = store.issue_enrollment_token(HOUR).unwrap();
    store
        .enroll_device(issued.token.as_str(), name)
        .unwrap()
        .device
        .id
}

/// The store record of the device `id`, as it stands.
fn record(store: &Store, id: &DeviceId) -> Device {
    store
        .devices()
        .unwrap()
        .into_iter()
        .find(|device| device.id == *id)
        .unwrap()
}

/// The outcome of remote terminal input from the device `id`, decided under
/// `policy` with the principal of its store record as it stands.
fn terminal_input(store: &Store, policy: &ApprovalPolicy, id: &DeviceId) -> Outcome {
    policy.decide(
        &ActionKind::TerminalInput,
        &PolicyPrincipal::device(&record(store, id)),
    )
}

#[test]
fn terminal_input_from_a_device_follows_its_grant_and_its_revocation() {
    let dir = scratch("terminal-input");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record.id;
    let device = enroll(&store, "laptop");
    let other = enroll(&store, "phone");
    let custom = ApprovalPolicy {
        timeout_ms: 1_000,
        claude_code_allowed_tools: vec!["Read".to_owned()],
    };
    store.set_approval_policy(&workspace, &custom).unwrap();
    for policy in [
        ApprovalPolicy::DEFAULT,
        store.approval_policy(&workspace).unwrap().unwrap(),
    ] {
        // No grant: denied.
        assert_eq!(terminal_input(&store, &policy, &device), Outcome::Deny);
        // The local owner needs none.
        assert_eq!(
            policy.decide(&ActionKind::TerminalInput, &PolicyPrincipal::LocalOwner),
            Outcome::Allow
        );

        // Granted: allowed, for that device alone.
        store.grant_terminal_input(&device).unwrap();
        assert_eq!(terminal_input(&store, &policy, &device), Outcome::Allow);
        assert_eq!(terminal_input(&store, &policy, &other), Outcome::Deny);

        // The grant revoked: denied again.
        store.revoke_terminal_input(&device).unwrap();
        assert_eq!(terminal_input(&store, &policy, &device), Outcome::Deny);
    }

    // A granted device that is revoked is denied, though its record keeps
    // the time of the grant.
    store.grant_terminal_input(&other).unwrap();
    assert_eq!(
        terminal_input(&store, &ApprovalPolicy::DEFAULT, &other),
        Outcome::Allow
    );
    store.revoke_device(&other).unwrap();
    assert!(record(&store, &other).terminal_input_granted_at.is_some());
    assert_eq!(
        terminal_input(&store, &ApprovalPolicy::DEFAULT, &other),
        Outcome::Deny
    );
    // Granting a revoked device again changes nothing.
    store.grant_terminal_input(&other).unwrap();
    assert_eq!(
        terminal_input(&store, &ApprovalPolicy::DEFAULT, &other),
        Outcome::Deny
    );
}

#[test]
fn corrections_need_approval_and_tools_follow_the_stored_allow_list() {
    let dir = scratch("stored-policy");
    let store = Store::open(&dir).unwrap();
    let workspace = store.create_workspace("w").unwrap().record.id;
    let device = enroll(&store, "laptop");
    store.grant_terminal_input(&device).unwrap();
    let principals = [
        PolicyPrincipal::LocalOwner,
        PolicyPrincipal::device(&record(&store, &device)),
    ];
    let tool = |name: &str| ActionKind::ClaudeCodeTool {
        tool: name.to_owned(),
    };
    // The policy in effect, as the daemon reads it for each request.
    let in_effect = || {
        store
            .approval_policy(&workspace)
            .unwrap()
            .unwrap_or_default()
    };

    // The defaults: every tool needs an approval.
    for principal in &principals {
        assert_eq!(
            in_effect().decide(&ActionKind::SemanticCorrection, principal),
            Outcome::NeedsApproval
        );
        assert_eq!(
            in_effect().decide(&tool("Read"), principal),
            Outcome::NeedsApproval
        );
    }

    store
        .set_approval_policy(
            &workspace,
            &ApprovalPolicy {
                timeout_ms: 100,
                claude_code_allowed_tools: vec!["Read".to_owned(), "Grep".to_owned()],
            },
        )
        .unwrap();
    for principal in &principals {
        assert_eq!(
            in_effect().decide(&ActionKind::SemanticCorrection, principal),
            Outcome::NeedsApproval
        );
        assert_eq!(in_effect().decide(&tool("Read"), principal), Outcome::Allow);
        assert_eq!(in_effect().decide(&tool("Grep"), principal), Outcome::Allow);
        assert_eq!(
            in_effect().decide(&tool("Bash"), principal),
            Outcome::NeedsApproval
        );
    }

    // A reset brings the defaults back.
    assert!(store.reset_approval_policy(&workspace).unwrap());
    assert_eq!(in_effect(), ApprovalPolicy::DEFAULT);
    assert_eq!(
        in_effect().decide(&tool("Read"), &PolicyPrincipal::LocalOwner),
        Outcome::NeedsApproval
    );
}
