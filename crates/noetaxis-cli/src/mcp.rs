//! `noetaxis mcp`: a Model Context Protocol server over stdio that an
//! external agent launches, bound to one workspace and one session of a
//! running `noetaxisd`, offering read-only discovery tools
//! ([ADR 0031], [ADR 0032], [ADR 0033]), the execution of read-only
//! queries with the inspection of their results ([ADR 0038]), and the
//! proposal of a semantic correction, which waits for a person's decision
//! and which no tool of the server can decide.
//! Bound to an Agent block with `--agent-block`, as the run-local MCP
//! configuration of an Agent block launches it ([ADR 0041]), it also offers
//! the permission tool Claude Code asks before it uses a tool, which the
//! daemon decides by the workspace's approval policy or a person's decision.
//!
//! The server reaches the daemon only through `noetaxis-protocol` and the
//! CLI's client ([`crate::daemon_client`]), as a local client with the state
//! directory's address and local token or as an enrolled device over pinned
//! TLS, chosen by the same flags and variables as `noetaxis daemon`; it never
//! depends on the daemon crate ([ADR 0027]).
//!
//! - At startup it connects once and checks that the workspace exists and
//!   that the session is one of its open sessions, and, with
//!   `--agent-block`, that the block is an Agent block of that session;
//!   otherwise it prints one `error:` line on stderr and exits with status 1
//!   before it reads stdin.
//! - It then serves MCP on stdin and stdout with rmcp's stdio transport:
//!   stdout carries only MCP messages, anything else goes to stderr, and the
//!   server exits with status 0 when stdin closes.
//! - Each tool call opens its own protocol connection, finding the daemon
//!   again from its files, so a daemon that stopped is a tool error with the
//!   code `daemon_unreachable`, and a later call succeeds once a daemon runs
//!   again on the same state directory.
//! - Every tool failure, a daemon refusal included, is a tool result with
//!   `isError: true` ([`error`]); a JSON-RPC error is left for what is not a
//!   call of a declared tool, such as an unknown tool name or a malformed
//!   request.
//! - Every successful result is bounded by `--max-items` and `--max-bytes`
//!   and says whether it was cut with `truncated` ([`bounds`]).
//!
//! The agent's identity is the principal the daemon authenticates, the local
//! owner of the token or the enrolled device, together with the bound
//! workspace and session; the client name the agent reports in the MCP
//! handshake is only a label ([ADR 0032]).
//! `execute_query` and `propose_semantic_correction` pass that label to the
//! daemon, which records it in the attribution of the query or the approval
//! as reported by the client, beside the principal it authenticated itself
//! ([ADR 0034]); a label the protocol would refuse, an empty name or one
//! longer than 128 bytes or with a control character, is left out instead.
//! A server bound to an Agent block names the block in every agent query
//! `execute_query` makes, so the daemon records it as the origin of the
//! query's artifact, and in every permission request of its permission tool
//! ([`tools`]).
//!
//! [ADR 0027]: ../../../docs/decisions/0027-phase-5-crate-boundary.md
//! [ADR 0031]: ../../../docs/decisions/0031-mcp-server-placement-and-transport.md
//! [ADR 0032]: ../../../docs/decisions/0032-mcp-agent-identity-and-attribution.md
//! [ADR 0033]: ../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md
//! [ADR 0034]: ../../../docs/decisions/0034-agent-request-identification-and-attribution.md
//! [ADR 0038]: ../../../docs/decisions/0038-mcp-query-tools.md
//! [ADR 0041]: ../../../docs/decisions/0041-claude-code-adapter.md

mod bounds;
mod error;
mod rows;
mod tools;

use std::path::PathBuf;

use clap::Args;
use noetaxis_protocol::{ClientLabel, ErrorCode, SessionState};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, ServerInitializeError};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::Failure;
use crate::daemon_client::{
    Client, ClientError, Endpoint, StateDirEnvironment, Target, device_file,
};
use crate::daemon_remote::DEVICE_VAR;
use bounds::{Caps, DEFAULT_MAX_BYTES, DEFAULT_MAX_ITEMS, MIN_MAX_BYTES};

/// The options of `noetaxis mcp`.
#[derive(Debug, Args)]
pub struct McpArgs {
    #[command(flatten)]
    target: Target,

    /// The workspace the server is bound to; every tool answers about its
    /// sources only.
    #[arg(long = "workspace", value_name = "WORKSPACE_ID")]
    workspace_id: String,

    /// The session of that workspace the server is bound to; it must be open
    /// when the server starts.
    #[arg(long = "session", value_name = "SESSION_ID")]
    session_id: String,

    /// The Agent block of that session the server runs for, as the MCP
    /// configuration of an Agent block names it: the server then offers the
    /// permission tool Claude Code asks before it uses a tool, and names the
    /// block in every query it runs.
    #[arg(long = "agent-block", value_name = "BLOCK_ID")]
    agent_block_id: Option<String>,

    /// The most items of one tool result, such as tables, columns or
    /// relationships, 200 by default and at most; the first ones are kept and
    /// the result says truncated: true.
    #[arg(
        long,
        value_name = "N",
        default_value_t = DEFAULT_MAX_ITEMS,
        value_parser = clap::value_parser!(u64).range(1..=DEFAULT_MAX_ITEMS)
    )]
    max_items: u64,

    /// The most bytes of one tool result's JSON text, 65536 by default and at
    /// most, 256 at least; whole items are dropped from the end until it fits
    /// and the result says truncated: true.
    #[arg(
        long,
        value_name = "BYTES",
        default_value_t = DEFAULT_MAX_BYTES,
        value_parser = clap::value_parser!(u64).range(MIN_MAX_BYTES..=DEFAULT_MAX_BYTES)
    )]
    max_bytes: u64,
}

/// What every tool call of one server needs: how to find the daemon, the
/// workspace and session it is bound to, the Agent block it runs for, if
/// any, and its caps.
pub(crate) struct Binding {
    target: Target,
    device: Option<PathBuf>,
    environment: StateDirEnvironment,
    workspace_id: String,
    session_id: String,
    agent_block_id: Option<String>,
    caps: Caps,
}

impl Binding {
    /// A new protocol connection to the daemon, found again from the flags,
    /// the variables and the files of the state directory or the device
    /// credential.
    pub(crate) async fn connect(&self) -> Result<Client, ClientError> {
        let endpoint = Endpoint::find(&self.target, self.device.as_deref(), &self.environment)?;
        Client::open(&endpoint).await
    }

    /// Checks that the bound workspace exists, that the bound session is one
    /// of its sessions and open, and that the bound Agent block, if any, is
    /// an Agent block of that session.
    async fn check(&self) -> Result<(), ClientError> {
        let mut client = self.connect().await?;
        let shown = client.show_workspace(&self.workspace_id).await?;
        let session = shown
            .sessions
            .iter()
            .find(|session| session.id == self.session_id)
            .ok_or_else(|| {
                ClientError::Local(format!(
                    "the workspace {} has no session {}; give an open session of it with \
                     --session",
                    self.workspace_id, self.session_id
                ))
            })?;
        if session.state != SessionState::Open {
            return Err(ClientError::Local(format!(
                "the session {} of the workspace {} is closed; give an open session with \
                 --session",
                self.session_id, self.workspace_id
            )));
        }
        let Some(block_id) = &self.agent_block_id else {
            return Ok(());
        };
        let not_of_session = || {
            ClientError::Local(format!(
                "the session {} has no Agent block {block_id}; give an Agent block of it with \
                 --agent-block",
                self.session_id
            ))
        };
        // An Agent block of another session is not told apart from none.
        let agent = match client.show_agent(block_id).await {
            Ok(shown) => shown.agent,
            Err(ClientError::Refused(body)) if body.code == ErrorCode::UnknownAgentBlock => {
                return Err(not_of_session());
            }
            Err(error) => return Err(error),
        };
        if agent.session_id == self.session_id && agent.workspace_id == self.workspace_id {
            Ok(())
        } else {
            Err(not_of_session())
        }
    }
}

/// The MCP server: its handler of `tools/list` and `tools/call`.
struct Server {
    binding: Binding,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("noetaxis", env!("CARGO_PKG_VERSION")))
            .with_instructions(format!(
                "Tools over the data sources of the Noetaxis workspace {} (session {}). Start \
                 with list_sources; the tools that name a source take a source_id from it. \
                 The discovery tools read only and run nothing. execute_query runs one \
                 read-only SQL statement as a query of this session, recorded in the \
                 workspace for every attached client and bounded by the workspace's query \
                 policy, and answers a preview of its rows; inspect_artifact reads more of \
                 them by pages. A write or several statements in one are refused, and no tool \
                 changes a data source. propose_semantic_correction proposes a verdict on a \
                 relationship from list_relationships and waits until a person approves or \
                 denies it, or the workspace's approval timeout denies it; only an approval \
                 records the verdict, and no tool of this server can decide. Every result is \
                 bounded and says truncated: true when it was cut.{}",
                self.binding.workspace_id,
                self.binding.session_id,
                self.binding
                    .agent_block_id
                    .as_ref()
                    .map(|block_id| format!(
                        " This server runs for the Agent block {block_id}: Claude Code asks \
                         permission_prompt before it uses a tool, and the answer is allow or \
                         deny with the documented permission prompt shape."
                    ))
                    .unwrap_or_default()
            ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools::declared(
            self.binding.agent_block_id.is_some(),
        )))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // The client reports its name and version in the initialize handshake
        // of the earlier protocol versions, and in the `_meta` of each
        // request of the stateless 2026-07-28 version, which Claude Code
        // 2.1.353 speaks without any handshake; rmcp answers either.
        let client = context
            .client_info()
            .and_then(|info| client_label(&info.name, &info.version));
        match tools::call(&self.binding, &request.name, request.arguments, client).await {
            // Claude Code reads a permission answer from one text block and
            // refuses one that also has structured content.
            Some(Ok(value)) if request.name == tools::PERMISSION_PROMPT => {
                Ok(CallToolResult::success(vec![ContentBlock::text(value.to_string())]).into())
            }
            Some(Ok(value)) => Ok(CallToolResult::structured(value).into()),
            Some(Err(error)) => Ok(error.into_result().into()),
            None => Err(ErrorData::invalid_params(
                format!("unknown tool: {}", request.name),
                None,
            )),
        }
    }
}

/// The client label of the name and version an MCP client reported in its
/// handshake, or `None` when the protocol would refuse it
/// ([`ClientLabel::is_valid`]).
fn client_label(name: &str, version: &str) -> Option<ClientLabel> {
    Some(ClientLabel {
        name: name.to_owned(),
        version: version.to_owned(),
    })
    .filter(ClientLabel::is_valid)
}

/// Runs `noetaxis mcp` with `args` until stdin closes.
pub fn run(args: McpArgs) -> Result<(), Failure> {
    let device = device_file(&args.target, std::env::var_os(DEVICE_VAR));
    let binding = Binding {
        target: args.target,
        device,
        environment: StateDirEnvironment::from_process(),
        workspace_id: args.workspace_id,
        session_id: args.session_id,
        agent_block_id: args.agent_block_id,
        caps: Caps::new(args.max_items, args.max_bytes),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| ClientError::Local(format!("cannot start the server runtime: {error}")))?;
    let served = runtime.block_on(serve(binding));
    // A read of stdin that never ends must not hold the process.
    runtime.shutdown_background();
    served
}

/// Checks the binding, then serves MCP on stdin and stdout until stdin
/// closes.
///
/// A stdin that closes before the client's initialize request, such as
/// `</dev/null` when an operator tries the server by hand, is the end of
/// input like any other and exits with status 0, writing nothing.
async fn serve(binding: Binding) -> Result<(), Failure> {
    binding.check().await?;
    let running = match rmcp::serve_server(Server { binding }, rmcp::transport::stdio()).await {
        Ok(running) => running,
        Err(ServerInitializeError::ConnectionClosed(_)) => return Ok(()),
        Err(error) => {
            return Err(ClientError::Local(format!(
                "the MCP client did not complete the handshake: {error}"
            ))
            .into());
        }
    };
    running
        .waiting()
        .await
        .map_err(|error| ClientError::Local(format!("the MCP server failed: {error}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reported_client_is_a_label_only_when_the_protocol_takes_it() {
        assert_eq!(
            client_label("claude-code", "2.1.0"),
            Some(ClientLabel {
                name: "claude-code".to_owned(),
                version: "2.1.0".to_owned(),
            })
        );
        assert!(client_label("agent", "").is_some());
        assert!(client_label(&"n".repeat(ClientLabel::MAX_LEN), "1").is_some());
        assert_eq!(client_label("", "1"), None);
        assert_eq!(client_label(" ", "1"), None);
        assert_eq!(
            client_label(&"n".repeat(ClientLabel::MAX_LEN + 1), "1"),
            None
        );
        assert_eq!(
            client_label("agent", &"9".repeat(ClientLabel::MAX_LEN + 1)),
            None
        );
        assert_eq!(client_label("agent\nlocal_owner", "1"), None);
        assert_eq!(client_label("agent", "1\r"), None);
    }
}
