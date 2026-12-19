//! The approval rules of a workspace: which requests the daemon allows,
//! denies or holds for a person's decision, and how long a held request
//! waits.
//!
//! # Outcomes
//!
//! [`ApprovalPolicy::decide`] answers one of three [`Outcome`]s for an
//! [`ActionKind`] asked for by a [`PolicyPrincipal`]:
//!
//! | Action                       | Outcome                                                   |
//! |------------------------------|-----------------------------------------------------------|
//! | a semantic correction        | needs approval, under every configuration                 |
//! | a Claude Code tool           | allow when the workspace's allow list names the tool, else needs approval |
//! | remote terminal input        | allow for the local owner and for a device holding the grant, else deny |
//!
//! The terminal operations of the service ([`crate::service::terminals`])
//! take the decision for [`ActionKind::TerminalInput`] for every creation,
//! input, resize and signal of a terminal, and refuse every outcome but
//! [`Outcome::Allow`].
//!
//! The decision takes the policy, the kind of action and the principal, and
//! nothing else: never a statement, a reason, a label, a row nor any other
//! text a request carries, so no such text changes its outcome.
//! The one text it compares is a Claude Code tool's name, for equality
//! with a name of the allow list.
//!
//! # Principals
//!
//! The local owner is a client of the local listener with the local token.
//! A device's principal holds the terminal input grant only when its store
//! record holds one and the device is not revoked
//! ([`PolicyPrincipal::device`]), so revoking a device takes its grant with
//! it, whatever the grant column says.
//!
//! # Which policy
//!
//! Each workspace has one approval policy, read from the store when it is
//! needed, so a change applies to the next request without a restart.
//! A workspace without one runs under [`ApprovalPolicy::DEFAULT`]: an
//! approval waits [`DEFAULT_APPROVAL_TIMEOUT_MS`] milliseconds before its
//! timeout denies it, and the Claude Code allow list is empty, so every
//! tool needs an approval.
//! Only the administrative command `noetaxisd workspace approvals` sets or
//! resets it, and only `noetaxisd device grant-terminal-input` and
//! `revoke-terminal-input` change a grant; no request of the protocol
//! changes either.
//!
//! # Bounds of a policy
//!
//! A policy the store keeps passes [`ApprovalPolicy::check`]: a timeout of
//! [`MIN_APPROVAL_TIMEOUT_MS`] to [`MAX_APPROVAL_TIMEOUT_MS`] milliseconds,
//! and at most [`MAX_ALLOWED_TOOLS`] distinct tool names, each 1 to
//! [`MAX_TOOL_NAME_LEN`] ASCII letters, digits, `_`, `-` and `.`, which
//! spell every Claude Code tool, MCP tools (`mcp__<server>__<tool>`)
//! included, and keep the line of the administrative command one line.

use noetaxis_protocol as protocol;

use crate::id::WorkspaceId;
use crate::store::Device;

/// How long an approval waits for a decision under the default policy, in
/// milliseconds: 5 minutes.
pub const DEFAULT_APPROVAL_TIMEOUT_MS: u64 = 5 * 60 * 1000;

/// The shortest approval timeout a policy may set, in milliseconds.
pub const MIN_APPROVAL_TIMEOUT_MS: u64 = 100;

/// The longest approval timeout a policy may set, in milliseconds: one day.
pub const MAX_APPROVAL_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;

/// The most tools a Claude Code allow list may name.
pub const MAX_ALLOWED_TOOLS: usize = 64;

/// The longest tool name of a Claude Code allow list, in bytes.
pub const MAX_TOOL_NAME_LEN: usize = 128;

/// What the policy answers for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The daemon does what is asked without asking anyone.
    Allow,
    /// The daemon refuses what is asked.
    Deny,
    /// The daemon asks a person and does what is asked only once one
    /// approves it.
    NeedsApproval,
}

/// The kind of action a request asks for, as the policy decides it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ActionKind {
    /// Record a verdict on a relationship of a source's graph.
    SemanticCorrection,
    /// Let Claude Code use one of its tools.
    ClaudeCodeTool {
        /// The tool's name, such as `Read` or `mcp__github__create_issue`.
        tool: String,
    },
    /// Write input to a terminal from another machine.
    TerminalInput,
}

/// Who asks, as the policy tells principals apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyPrincipal {
    /// The owner of the daemon's state directory, a client of the local
    /// listener with the local token.
    LocalOwner,
    /// An enrolled device on the remote listener.
    Device {
        /// Whether the device holds the terminal input grant: granted by an
        /// administrator and not revoked since, and the device not revoked.
        holds_terminal_input_grant: bool,
    },
}

impl PolicyPrincipal {
    /// The principal of the enrolled `device`, as its store record stands:
    /// it holds the terminal input grant only while the record holds one and
    /// the device is not revoked.
    pub fn device(device: &Device) -> Self {
        Self::Device {
            holds_terminal_input_grant: device.holds_terminal_input(),
        }
    }
}

/// The approval rules of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPolicy {
    /// How long an approval waits for a decision, in milliseconds, before its
    /// timeout denies it.
    pub timeout_ms: u64,
    /// The Claude Code tools whose permission requests are allowed without an
    /// approval.
    pub claude_code_allowed_tools: Vec<String>,
}

impl ApprovalPolicy {
    /// The policy of every workspace that has none of its own.
    pub const DEFAULT: Self = Self {
        timeout_ms: DEFAULT_APPROVAL_TIMEOUT_MS,
        claude_code_allowed_tools: Vec::new(),
    };

    /// Refuses a policy outside the bounds of a policy, naming the setting;
    /// see "Bounds of a policy" in the module documentation.
    pub fn check(&self) -> Result<(), String> {
        if !(MIN_APPROVAL_TIMEOUT_MS..=MAX_APPROVAL_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(format!(
                "the timeout_ms of an approval policy is from {MIN_APPROVAL_TIMEOUT_MS} to \
                 {MAX_APPROVAL_TIMEOUT_MS}, not {}",
                self.timeout_ms
            ));
        }
        let tools = &self.claude_code_allowed_tools;
        if tools.len() > MAX_ALLOWED_TOOLS {
            return Err(format!(
                "the Claude Code allow list of an approval policy names at most \
                 {MAX_ALLOWED_TOOLS} tools, not {}",
                tools.len()
            ));
        }
        for (index, tool) in tools.iter().enumerate() {
            if !is_tool_name(tool) {
                return Err(format!(
                    "`{}` is not a Claude Code tool name: a tool name is 1 to \
                     {MAX_TOOL_NAME_LEN} ASCII letters, digits, `_`, `-` and `.`",
                    tool.escape_default()
                ));
            }
            if tools[..index].contains(tool) {
                return Err(format!(
                    "the Claude Code allow list of an approval policy names the tool {tool} \
                     twice"
                ));
            }
        }
        Ok(())
    }

    /// Decides the `action` asked for by `principal`; see "Outcomes" in the
    /// module documentation.
    pub fn decide(&self, action: &ActionKind, principal: &PolicyPrincipal) -> Outcome {
        match action {
            ActionKind::SemanticCorrection => Outcome::NeedsApproval,
            ActionKind::ClaudeCodeTool { tool } => {
                if self.claude_code_allowed_tools.contains(tool) {
                    Outcome::Allow
                } else {
                    Outcome::NeedsApproval
                }
            }
            ActionKind::TerminalInput => match principal {
                PolicyPrincipal::LocalOwner
                | PolicyPrincipal::Device {
                    holds_terminal_input_grant: true,
                } => Outcome::Allow,
                PolicyPrincipal::Device {
                    holds_terminal_input_grant: false,
                } => Outcome::Deny,
            },
        }
    }

    /// The protocol form of the policy.
    pub fn to_protocol(&self) -> protocol::ApprovalPolicy {
        protocol::ApprovalPolicy {
            timeout_ms: self.timeout_ms,
            claude_code_allowed_tools: self.claude_code_allowed_tools.clone(),
        }
    }

    /// The line `noetaxisd workspace approvals` prints for the policy of the
    /// workspace `workspace_id`, which is the defaults when `is_default`:
    ///
    /// ```text
    /// approvals <workspace-id> origin=<default|workspace> timeout_ms=<n> claude_code_tools=<none|name,name,...>
    /// ```
    pub fn line(&self, workspace_id: &WorkspaceId, is_default: bool) -> String {
        let origin = if is_default { "default" } else { "workspace" };
        let tools = if self.claude_code_allowed_tools.is_empty() {
            "none".to_owned()
        } else {
            self.claude_code_allowed_tools.join(",")
        };
        format!(
            "approvals {workspace_id} origin={origin} timeout_ms={} claude_code_tools={tools}",
            self.timeout_ms
        )
    }
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Whether `name` is a Claude Code tool name a policy may keep.
fn is_tool_name(name: &str) -> bool {
    (1..=MAX_TOOL_NAME_LEN).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Every principal the policy tells apart.
    const PRINCIPALS: [PolicyPrincipal; 3] = [
        PolicyPrincipal::LocalOwner,
        PolicyPrincipal::Device {
            holds_terminal_input_grant: false,
        },
        PolicyPrincipal::Device {
            holds_terminal_input_grant: true,
        },
    ];

    /// Policies of every shape: the default, an allow list, the widest and
    /// the narrowest timeout.
    fn policies() -> Vec<ApprovalPolicy> {
        vec![
            ApprovalPolicy::DEFAULT,
            ApprovalPolicy {
                timeout_ms: MIN_APPROVAL_TIMEOUT_MS,
                claude_code_allowed_tools: tools(&["Read", "Grep"]),
            },
            ApprovalPolicy {
                timeout_ms: MAX_APPROVAL_TIMEOUT_MS,
                claude_code_allowed_tools: tools(&["Read", "Edit", "Write", "Bash", "WebFetch"]),
            },
        ]
    }

    #[test]
    fn the_default_policy_waits_five_minutes_and_allows_no_tool() {
        let policy = ApprovalPolicy::default();
        assert_eq!(
            policy,
            ApprovalPolicy {
                timeout_ms: 300_000,
                claude_code_allowed_tools: Vec::new(),
            }
        );
        assert_eq!(policy.check(), Ok(()));
        for tool in ["Read", "Bash", "mcp__github__create_issue"] {
            assert_eq!(
                policy.decide(
                    &ActionKind::ClaudeCodeTool {
                        tool: tool.to_owned()
                    },
                    &PolicyPrincipal::LocalOwner
                ),
                Outcome::NeedsApproval,
                "{tool}"
            );
        }
    }

    #[test]
    fn a_semantic_correction_needs_approval_under_every_configuration() {
        for policy in policies() {
            for principal in PRINCIPALS {
                assert_eq!(
                    policy.decide(&ActionKind::SemanticCorrection, &principal),
                    Outcome::NeedsApproval,
                    "{policy:?} {principal:?}"
                );
            }
        }
    }

    #[test]
    fn a_claude_code_tool_is_allowed_only_when_the_allow_list_names_it() {
        let policy = ApprovalPolicy {
            claude_code_allowed_tools: tools(&["Read", "mcp__noetaxis__list_sources"]),
            ..ApprovalPolicy::DEFAULT
        };
        for principal in PRINCIPALS {
            for (tool, outcome) in [
                ("Read", Outcome::Allow),
                ("mcp__noetaxis__list_sources", Outcome::Allow),
                ("Bash", Outcome::NeedsApproval),
                // Names are compared exactly, not by case or prefix.
                ("read", Outcome::NeedsApproval),
                ("Rea", Outcome::NeedsApproval),
                ("Read ", Outcome::NeedsApproval),
                ("mcp__noetaxis", Outcome::NeedsApproval),
                ("", Outcome::NeedsApproval),
            ] {
                let action = ActionKind::ClaudeCodeTool {
                    tool: tool.to_owned(),
                };
                assert_eq!(
                    policy.decide(&action, &principal),
                    outcome,
                    "{tool:?} {principal:?}"
                );
            }
        }
    }

    #[test]
    fn terminal_input_is_allowed_for_the_local_owner_and_a_granted_device_and_denied_otherwise() {
        for policy in policies() {
            for (principal, outcome) in [
                (PolicyPrincipal::LocalOwner, Outcome::Allow),
                (
                    PolicyPrincipal::Device {
                        holds_terminal_input_grant: true,
                    },
                    Outcome::Allow,
                ),
                (
                    PolicyPrincipal::Device {
                        holds_terminal_input_grant: false,
                    },
                    Outcome::Deny,
                ),
            ] {
                assert_eq!(
                    policy.decide(&ActionKind::TerminalInput, &principal),
                    outcome,
                    "{policy:?} {principal:?}"
                );
            }
        }
    }

    #[test]
    fn a_device_principal_holds_the_grant_only_while_granted_and_not_revoked() {
        let mut device = Device {
            id: crate::id::DeviceId::mint().unwrap(),
            name: "phone".to_owned(),
            enrolled_at: 10,
            revoked_at: None,
            terminal_input_granted_at: None,
        };
        let holds = |device: &Device| PolicyPrincipal::device(device);
        assert_eq!(
            holds(&device),
            PolicyPrincipal::Device {
                holds_terminal_input_grant: false
            }
        );
        device.terminal_input_granted_at = Some(20);
        assert_eq!(
            holds(&device),
            PolicyPrincipal::Device {
                holds_terminal_input_grant: true
            }
        );
        device.revoked_at = Some(30);
        assert_eq!(
            holds(&device),
            PolicyPrincipal::Device {
                holds_terminal_input_grant: false
            }
        );
    }

    #[test]
    fn a_policy_outside_its_bounds_is_refused_naming_the_setting() {
        let most: Vec<String> = (0..MAX_ALLOWED_TOOLS).map(|n| format!("tool{n}")).collect();
        for policy in [
            ApprovalPolicy {
                timeout_ms: MIN_APPROVAL_TIMEOUT_MS,
                claude_code_allowed_tools: Vec::new(),
            },
            ApprovalPolicy {
                timeout_ms: MAX_APPROVAL_TIMEOUT_MS,
                claude_code_allowed_tools: most.clone(),
            },
            ApprovalPolicy {
                claude_code_allowed_tools: vec![
                    "a".repeat(MAX_TOOL_NAME_LEN),
                    "mcp__my-server__tool.v2".to_owned(),
                ],
                ..ApprovalPolicy::DEFAULT
            },
        ] {
            assert_eq!(policy.check(), Ok(()), "{policy:?}");
        }
        for timeout_ms in [0, MIN_APPROVAL_TIMEOUT_MS - 1, MAX_APPROVAL_TIMEOUT_MS + 1] {
            let refused = ApprovalPolicy {
                timeout_ms,
                ..ApprovalPolicy::DEFAULT
            }
            .check()
            .unwrap_err();
            assert_eq!(
                refused,
                format!(
                    "the timeout_ms of an approval policy is from 100 to 86400000, not \
                     {timeout_ms}"
                )
            );
        }
        let mut too_many = most;
        too_many.push("one_more".to_owned());
        let refused = ApprovalPolicy {
            claude_code_allowed_tools: too_many,
            ..ApprovalPolicy::DEFAULT
        }
        .check()
        .unwrap_err();
        assert!(refused.contains("at most 64 tools, not 65"), "{refused}");
        for name in [
            String::new(),
            "a".repeat(MAX_TOOL_NAME_LEN + 1),
            "Bash(git:*)".to_owned(),
            "Read,Write".to_owned(),
            "two words".to_owned(),
            "line\nbreak".to_owned(),
            "Lesen\u{e4}".to_owned(),
        ] {
            let refused = ApprovalPolicy {
                claude_code_allowed_tools: vec![name.clone()],
                ..ApprovalPolicy::DEFAULT
            }
            .check()
            .unwrap_err();
            assert!(
                refused.contains("is not a Claude Code tool name"),
                "{refused}"
            );
            assert!(!refused.contains('\n'), "{refused}");
        }
        let refused = ApprovalPolicy {
            claude_code_allowed_tools: tools(&["Read", "Grep", "Read"]),
            ..ApprovalPolicy::DEFAULT
        }
        .check()
        .unwrap_err();
        assert!(refused.contains("names the tool Read twice"), "{refused}");
    }

    #[test]
    fn the_line_names_the_workspace_the_origin_the_timeout_and_the_tools() {
        let workspace = WorkspaceId::mint().unwrap();
        assert_eq!(
            ApprovalPolicy::DEFAULT.line(&workspace, true),
            format!(
                "approvals {workspace} origin=default timeout_ms=300000 claude_code_tools=none"
            )
        );
        let policy = ApprovalPolicy {
            timeout_ms: 250,
            claude_code_allowed_tools: tools(&["Read", "Grep"]),
        };
        assert_eq!(
            policy.line(&workspace, false),
            format!(
                "approvals {workspace} origin=workspace timeout_ms=250 claude_code_tools=Read,Grep"
            )
        );
        assert_eq!(
            policy.to_protocol(),
            protocol::ApprovalPolicy {
                timeout_ms: 250,
                claude_code_allowed_tools: tools(&["Read", "Grep"]),
            }
        );
    }
}
