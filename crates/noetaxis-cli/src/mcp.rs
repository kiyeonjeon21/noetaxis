//! `noetaxis mcp`: a Model Context Protocol server over stdio that an
//! external agent launches, bound to one workspace and one session of a
//! running `noetaxisd`, offering read-only discovery tools
//! ([ADR 0031], [ADR 0032], [ADR 0033]).
//!
//! The server reaches the daemon only through `noetaxis-protocol` and the
//! CLI's client ([`crate::daemon_client`]), as a local client with the state
//! directory's address and local token or as an enrolled device over pinned
//! TLS, chosen by the same flags and variables as `noetaxis daemon`; it never
//! depends on the daemon crate ([ADR 0027]).
//!
//! - At startup it connects once and checks that the workspace exists and
//!   that the session is one of its open sessions; otherwise it prints one
//!   `error:` line on stderr and exits with status 1 before it reads stdin.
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
//!
//! [ADR 0027]: ../../../docs/decisions/0027-phase-5-crate-boundary.md
//! [ADR 0031]: ../../../docs/decisions/0031-mcp-server-placement-and-transport.md
//! [ADR 0032]: ../../../docs/decisions/0032-mcp-agent-identity-and-attribution.md
//! [ADR 0033]: ../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md

mod bounds;
mod error;
mod tools;

use std::path::PathBuf;

use clap::Args;
use noetaxis_protocol::SessionState;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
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
/// workspace and session it is bound to, and its caps.
pub(crate) struct Binding {
    target: Target,
    device: Option<PathBuf>,
    environment: StateDirEnvironment,
    workspace_id: String,
    session_id: String,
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

    /// Checks that the bound workspace exists and that the bound session is
    /// one of its sessions and open.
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
        if session.state == SessionState::Open {
            Ok(())
        } else {
            Err(ClientError::Local(format!(
                "the session {} of the workspace {} is closed; give an open session with \
                 --session",
                self.session_id, self.workspace_id
            )))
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
                "Read-only discovery tools over the data sources of the Noetaxis workspace {} \
                 (session {}). Start with list_sources; every other tool takes a source_id \
                 from it. Every result is bounded and says truncated: true when it was cut. \
                 Nothing these tools do runs a query or changes anything.",
                self.binding.workspace_id, self.binding.session_id
            ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools::declared()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match tools::call(&self.binding, &request.name, request.arguments).await {
            Some(Ok(value)) => Ok(CallToolResult::structured(value).into()),
            Some(Err(error)) => Ok(error.into_result().into()),
            None => Err(ErrorData::invalid_params(
                format!("unknown tool: {}", request.name),
                None,
            )),
        }
    }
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
async fn serve(binding: Binding) -> Result<(), Failure> {
    binding.check().await?;
    let running = rmcp::serve_server(Server { binding }, rmcp::transport::stdio())
        .await
        .map_err(|error| {
            ClientError::Local(format!(
                "the MCP client did not complete the handshake: {error}"
            ))
        })?;
    running
        .waiting()
        .await
        .map_err(|error| ClientError::Local(format!("the MCP server failed: {error}")))?;
    Ok(())
}
