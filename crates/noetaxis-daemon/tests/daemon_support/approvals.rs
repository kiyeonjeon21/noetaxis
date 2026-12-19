//! Correction proposals and approvals of a real `noetaxisd run`, for the
//! tests of approvals.
//!
//! A [`Workbench`] is one client of a daemon with a workspace, an open
//! session and a discovered SQLite source of its own, a copy of the core's
//! sample database: it proposes corrections to the source's graph, reads
//! approvals and the workspace's latest sequence number, and reads the
//! state of the graph a decision may change ([`GraphState`]): the verified
//! knowledge and the schema the daemon answers, and the decisions of the
//! graph file, read with the core's [`GraphStore`].
//! [`decision`] is the body of a decision, for a client of either listener.
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary of approvals includes it with
//! `#[path = "daemon_support/approvals.rs"] mod approval_support;` beside
//! `mod daemon_support;` at its root, and uses all of it.

use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_core::graph::store::GraphStore;
use noetaxis_daemon::state_dir::GRAPHS_DIR;
use noetaxis_protocol::local;
use noetaxis_protocol::{
    Approval, CreateSessionResponse, CreateWorkspaceResponse, DiscoverSourceResponse,
    ListApprovalsResponse, ProposeCorrectionResponse, RegisterSourceResponse, ShowApprovalResponse,
    ShowWorkspaceResponse,
};
use serde_json::{Value, json};

use crate::daemon_support::{Client, Daemon, Reply};

/// The inferred relationship of the sample database, which no decision
/// approved: it is not verified knowledge until one does.
pub const INFERRED: &str = "Shipments.order_id->Orders.id";

/// A declared relationship of the sample database, which no decision
/// approved either.
pub const DECLARED: &str = "OrderItems.sku->Products.sku";

/// One client of a daemon with a workspace, an open session and a
/// discovered source.
pub struct Workbench {
    /// The connection.
    pub client: Client,
    /// The workspace.
    pub workspace_id: String,
    /// The open session of the workspace.
    pub session_id: String,
    /// The discovered SQLite source of the workspace.
    pub source_id: String,
    /// The source's graph file in the daemon's state directory.
    pub graph: PathBuf,
}

/// What a decision may change of a source's graph: the verified knowledge
/// and the schema the daemon answers, and the decisions of its graph file.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphState {
    /// The `items` of the verified knowledge.
    pub knowledge: Value,
    /// The `tables` of the schema.
    pub schema: Value,
    /// Every decision of the graph file, in the order recorded: its key,
    /// its verdict and who recorded it.
    pub decisions: Vec<(String, String, String)>,
}

impl Workbench {
    /// A new client of `daemon`, running on `state_dir`, with a new
    /// workspace named `name`, a session in it and a source of a copy of
    /// the sample database made in `dir`, discovered.
    pub fn open(daemon: &Daemon, state_dir: &Path, dir: &Path, name: &str) -> Self {
        let mut client = daemon.client();
        let created: CreateWorkspaceResponse = client
            .post(
                local::WORKSPACES_PATH,
                Some(&format!("workspace-{name}")),
                &json!({ "name": name }).to_string(),
            )
            .json();
        let workspace_id = created.workspace.id;
        let session: CreateSessionResponse = client
            .post(
                &local::sessions_path(&workspace_id),
                Some(&format!("session-{name}")),
                "{}",
            )
            .json();
        let copy = dir.join(format!("{name}.db"));
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../noetaxis-core/tests/fixtures/sample.db"),
            &copy,
        )
        .unwrap();
        let registered: RegisterSourceResponse = client
            .post(
                &local::sources_path(&workspace_id),
                Some(&format!("register-{name}")),
                &json!({ "name": "shop", "kind": "sqlite", "location": copy.to_str().unwrap() })
                    .to_string(),
            )
            .json();
        let source_id = registered.source.id;
        let discovered: DiscoverSourceResponse = client
            .post(
                &local::discover_source_path(&source_id),
                Some(&format!("discover-{name}")),
                "{}",
            )
            .json();
        assert_eq!(discovered.revision, 1);
        let graph = state_dir
            .join(GRAPHS_DIR)
            .join(format!("{source_id}.sqlite3"));
        assert!(graph.is_file(), "{}", graph.display());
        Self {
            client,
            workspace_id,
            session_id: session.session.id,
            source_id,
            graph,
        }
    }

    /// Sends the correction proposal `body` in the session under the key
    /// `key`.
    pub fn send_proposal(&mut self, key: &str, body: &Value) -> Reply {
        self.client.post(
            &local::correction_proposals_path(&self.session_id),
            Some(key),
            &body.to_string(),
        )
    }

    /// Proposes `verdict` on the relationship `relationship_key` of the
    /// source under the key `key`, and answers the pending approval.
    pub fn propose(
        &mut self,
        key: &str,
        relationship_key: &str,
        verdict: &str,
    ) -> ProposeCorrectionResponse {
        let body = json!({
            "source_id": self.source_id,
            "relationship_key": relationship_key,
            "verdict": verdict,
        });
        let proposed: ProposeCorrectionResponse = self.send_proposal(key, &body).json();
        assert_eq!(proposed.approval.state.as_str(), "pending");
        proposed
    }

    /// The approval `approval_id` as it stands.
    pub fn approval(&mut self, approval_id: &str) -> Approval {
        let shown: ShowApprovalResponse =
            self.client.get(&local::approval_path(approval_id)).json();
        shown.approval
    }

    /// The approvals of the workspace, the pending ones only when
    /// `pending_only`.
    pub fn approvals(&mut self, pending_only: bool) -> Vec<Approval> {
        let path = if pending_only {
            local::pending_approvals_uri(&self.workspace_id)
        } else {
            local::approvals_path(&self.workspace_id)
        };
        let listed: ListApprovalsResponse = self.client.get(&path).json();
        listed.approvals
    }

    /// The sequence number of the workspace's latest event.
    pub fn last_seq(&mut self) -> u64 {
        let shown: ShowWorkspaceResponse = self
            .client
            .get(&local::workspace_path(&self.workspace_id))
            .json();
        shown.workspace.last_seq
    }

    /// The state of the source's graph as it stands.
    pub fn graph_state(&mut self) -> GraphState {
        let knowledge: Value = self
            .client
            .get(&local::verified_knowledge_path(&self.source_id))
            .json();
        let schema: Value = self
            .client
            .get(&local::source_schema_path(&self.source_id))
            .json();
        let graph = GraphStore::open_existing(&self.graph).unwrap();
        let decisions = graph
            .decisions()
            .unwrap()
            .into_iter()
            .map(|record| {
                (
                    record.key,
                    record.decision.verdict.as_str().to_owned(),
                    record.decision.recorded_by,
                )
            })
            .collect();
        GraphState {
            knowledge: knowledge["items"].clone(),
            schema: schema["tables"].clone(),
            decisions,
        }
    }
}

/// The body of the decision `decision`, `approve` or `deny`.
pub fn decision(decision: &str) -> String {
    json!({ "decision": decision }).to_string()
}
