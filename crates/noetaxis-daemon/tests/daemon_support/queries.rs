//! Queries and artifacts of a real `noetaxisd run`, for the tests of SQL
//! blocks, queries and artifacts.
//!
//! A [`Desk`] is one client of a daemon with a workspace and an open session
//! of its own: it registers sources, creates SQL blocks, executes them,
//! waits for a query to reach a state by polling it until [`DEADLINE`],
//! shows and deletes artifacts and reads their pages, decoded with the Arrow
//! IPC stream reader.
//! The poll pauses [`POLL_INTERVAL`] between two reads of the query; no
//! assertion waits on a fixed sleep, only on a state the daemon reports.
//! [`Follower`] is one event stream of a workspace, a blocking WebSocket
//! client whose reads wait at most [`DEADLINE`], and [`replay`] reads every
//! event after a cursor.
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary of queries includes it with
//! `#[path = "daemon_support/queries.rs"] mod query_support;` beside
//! `mod daemon_support;` at its root, and uses all of it.

use std::io::Cursor;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use arrow_ipc::reader::StreamReader;
use noetaxis_core::{RecordBatch, SchemaRef};
use noetaxis_protocol::local::{self, ARROW_STREAM_CONTENT_TYPE, AUTHORIZATION_HEADER, bearer};
use noetaxis_protocol::{
    Artifact, Block, CreateSessionResponse, CreateSqlBlockResponse, CreateWorkspaceResponse, Event,
    ExecuteBlockResponse, ExecutionState, Query, RegisterSourceResponse, ServerMessage,
    ShowArtifactResponse, ShowQueryResponse, ShowWorkspaceResponse, Subscribed,
};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message, WebSocket};

use crate::daemon_support::{Client, DEADLINE, Daemon, RawReply, Reply};

/// How long a poll of a query pauses before it reads the query again.
pub const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The idempotency keys this process made so far.
static KEYS: AtomicU64 = AtomicU64::new(0);

/// A fresh idempotency key that names what it is for.
pub fn key(purpose: &str) -> String {
    format!("{purpose}-{}", KEYS.fetch_add(1, Ordering::Relaxed))
}

/// One client of a daemon with a workspace and an open session.
pub struct Desk {
    /// The connection.
    pub client: Client,
    /// The workspace.
    pub workspace_id: String,
    /// The open session of the workspace.
    pub session_id: String,
}

impl Desk {
    /// A new client of `daemon` with a new workspace named `name` and a new
    /// session in it.
    pub fn open(daemon: &Daemon, name: &str) -> Self {
        let mut client = daemon.client();
        let created: CreateWorkspaceResponse = client
            .post(
                local::WORKSPACES_PATH,
                Some(&key("workspace")),
                &json!({ "name": name }).to_string(),
            )
            .json();
        let workspace_id = created.workspace.id;
        let session: CreateSessionResponse = client
            .post(
                &local::sessions_path(&workspace_id),
                Some(&key("session")),
                "{}",
            )
            .json();
        Self {
            client,
            workspace_id,
            session_id: session.session.id,
        }
    }

    /// Registers the source of the registration body `body` in the
    /// workspace and answers its ID.
    pub fn register(&mut self, body: &Value) -> String {
        let registered: RegisterSourceResponse = self
            .client
            .post(
                &local::sources_path(&self.workspace_id),
                Some(&key("register")),
                &body.to_string(),
            )
            .json();
        registered.source.id
    }

    /// Sends the creation of an SQL block with the body `body` in the
    /// session, under the key `key`.
    pub fn create_block(&mut self, key: &str, body: &Value) -> Reply {
        self.client.post(
            &local::blocks_path(&self.session_id),
            Some(key),
            &body.to_string(),
        )
    }

    /// Creates an SQL block of `statement` on the source `source_id` with
    /// the limits of the object `limits`, such as `{"max_rows": 3}`.
    pub fn sql_block(&mut self, source_id: &str, statement: &str, limits: &Value) -> Block {
        let mut body = json!({ "statement": statement, "source_id": source_id });
        if let (Some(body), Some(limits)) = (body.as_object_mut(), limits.as_object()) {
            body.extend(limits.clone());
        }
        let created: CreateSqlBlockResponse = self.create_block(&key("block"), &body).json();
        assert_eq!(created.block.block_type, "sql");
        assert_eq!(created.block.lifecycle, "draft");
        created.block
    }

    /// Sends the execution of the block `block_id` under the key `key`.
    pub fn execute_with(&mut self, block_id: &str, key: &str) -> Reply {
        self.client
            .post(&local::execute_block_path(block_id), Some(key), "")
    }

    /// Executes the block `block_id` and answers the new query, which is
    /// queued.
    pub fn execute(&mut self, block_id: &str) -> Query {
        let executed: ExecuteBlockResponse = self.execute_with(block_id, &key("execute")).json();
        assert_eq!(executed.query.state, ExecutionState::Queued);
        assert_eq!(executed.query.block_id, block_id);
        executed.query
    }

    /// Creates an SQL block of `statement` on `source_id` with `limits`,
    /// executes it and answers the query once it reached a final state.
    pub fn run(&mut self, source_id: &str, statement: &str, limits: &Value) -> Query {
        let block = self.sql_block(source_id, statement, limits);
        let query = self.execute(&block.id);
        self.wait_until(&query.id, ExecutionState::is_terminal)
    }

    /// The query `query_id` as it stands.
    pub fn show(&mut self, query_id: &str) -> Query {
        let shown: ShowQueryResponse = self.client.get(&local::query_path(query_id)).json();
        shown.query
    }

    /// The query `query_id` once it is in `state`; it fails when the query
    /// reaches another final state first.
    pub fn wait_for(&mut self, query_id: &str, state: ExecutionState) -> Query {
        let query = self.wait_until(query_id, |reached| {
            *reached == state || reached.is_terminal()
        });
        assert_eq!(query.state, state, "{query:?}");
        query
    }

    /// The query `query_id` once its state satisfies `reached`, polled until
    /// [`DEADLINE`].
    pub fn wait_until(
        &mut self,
        query_id: &str,
        reached: impl Fn(&ExecutionState) -> bool,
    ) -> Query {
        let started = Instant::now();
        loop {
            let query = self.show(query_id);
            if reached(&query.state) {
                return query;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "query {query_id} is still {} after {DEADLINE:?}",
                query.state
            );
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// Sends the cancel of the query `query_id` under the key `key`.
    pub fn cancel_with(&mut self, query_id: &str, key: &str) -> Reply {
        self.client
            .post(&local::cancel_query_path(query_id), Some(key), "")
    }

    /// The metadata of the artifact `artifact_id`.
    pub fn artifact(&mut self, artifact_id: &str) -> Artifact {
        let shown: ShowArtifactResponse =
            self.client.get(&local::artifact_path(artifact_id)).json();
        shown.artifact
    }

    /// The page of at most `limit` rows from the row `offset` of the
    /// artifact `artifact_id`, as the daemon answers it.
    pub fn page(&mut self, artifact_id: &str, offset: u64, limit: u64) -> RawReply {
        self.client.send_raw(
            "GET",
            &local::artifact_page_uri(artifact_id, offset, limit),
            &[],
            None,
        )
    }

    /// The schema and the batches of a page, which must be answered as an
    /// Arrow IPC stream whose first message is the schema.
    pub fn read_page(
        &mut self,
        artifact_id: &str,
        offset: u64,
        limit: u64,
    ) -> (SchemaRef, Vec<RecordBatch>) {
        let page = self.page(artifact_id, offset, limit);
        assert_eq!(
            page.status,
            200,
            "{:?}",
            String::from_utf8_lossy(&page.body)
        );
        assert_eq!(
            page.content_type.as_deref(),
            Some(ARROW_STREAM_CONTENT_TYPE)
        );
        decode(&page.body)
    }

    /// Every row of the artifact `artifact_id`, read by pages of at most
    /// `limit` rows until a page holds fewer, with the schema of each page.
    pub fn read_all(
        &mut self,
        artifact_id: &str,
        limit: u64,
    ) -> (Vec<SchemaRef>, Vec<RecordBatch>) {
        let (mut schemas, mut batches, mut offset) = (Vec::new(), Vec::new(), 0);
        loop {
            let (schema, page) = self.read_page(artifact_id, offset, limit);
            let held = rows(&page) as u64;
            assert!(held <= limit, "a page of limit {limit} held {held} rows");
            schemas.push(schema);
            batches.extend(page);
            offset += held;
            if held < limit {
                return (schemas, batches);
            }
        }
    }

    /// Sends the deletion of the artifact `artifact_id` under the key `key`.
    pub fn delete_with(&mut self, artifact_id: &str, key: &str) -> Reply {
        self.client
            .post(&local::delete_artifact_path(artifact_id), Some(key), "")
    }

    /// The sequence number of the workspace's latest event.
    pub fn last_seq(&mut self) -> u64 {
        let shown: ShowWorkspaceResponse = self
            .client
            .get(&local::workspace_path(&self.workspace_id))
            .json();
        shown.workspace.last_seq
    }
}

/// The schema and the batches of `page`, an Arrow IPC stream whose first
/// message must be the schema.
pub fn decode(page: &[u8]) -> (SchemaRef, Vec<RecordBatch>) {
    let reader = StreamReader::try_new(Cursor::new(page), None).unwrap();
    let schema = reader.schema();
    let batches: Vec<RecordBatch> = reader.map(Result::unwrap).collect();
    (schema, batches)
}

/// How many rows `batches` hold.
pub fn rows(batches: &[RecordBatch]) -> usize {
    batches.iter().map(RecordBatch::num_rows).sum()
}

/// Asserts that `left` and `right` hold the same rows in the same order,
/// however they are cut into batches.
#[track_caller]
pub fn assert_same_rows(left: &[RecordBatch], right: &[RecordBatch]) {
    assert_eq!(rows(left), rows(right), "row counts");
    let single_rows = |batches: &[RecordBatch]| -> Vec<RecordBatch> {
        batches
            .iter()
            .flat_map(|batch| (0..batch.num_rows()).map(move |row| batch.slice(row, 1)))
            .collect()
    };
    for (index, (left, right)) in single_rows(left)
        .iter()
        .zip(single_rows(right).iter())
        .enumerate()
    {
        assert_eq!(left.columns(), right.columns(), "row {index}");
    }
}

/// One event stream of a workspace.
pub struct Follower {
    socket: WebSocket<TcpStream>,
}

impl Follower {
    /// Subscribes to the event stream of `workspace_id` of `daemon` after
    /// the cursor `after`.
    pub fn subscribe(daemon: &Daemon, workspace_id: &str, after: u64) -> (Self, Subscribed) {
        let stream = TcpStream::connect(daemon.address()).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        stream.set_write_timeout(Some(DEADLINE)).unwrap();
        let mut request = format!(
            "ws://{}{}",
            daemon.address(),
            local::events_path(workspace_id)
        )
        .into_client_request()
        .unwrap();
        request.headers_mut().insert(
            AUTHORIZATION_HEADER,
            HeaderValue::from_str(&bearer(daemon.token())).unwrap(),
        );
        let (socket, response) = tungstenite::client(request, stream).unwrap();
        assert_eq!(response.status().as_u16(), 101);
        let mut follower = Self { socket };
        follower
            .socket
            .send(Message::text(
                json!({ "type": "subscribe", "versions": [1], "after": after }).to_string(),
            ))
            .unwrap();
        match follower.message() {
            ServerMessage::Subscribed(subscribed) => (follower, subscribed),
            other => panic!("expected subscribed, got {other:?}"),
        }
    }

    fn message(&mut self) -> ServerMessage {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str(text.as_str())
                        .unwrap_or_else(|error| panic!("{error}: {}", text.as_str()));
                }
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(other) => panic!("expected a text message, got {other:?}"),
                Err(error) => panic!("no message within {DEADLINE:?}: {error}"),
            }
        }
    }

    /// The next event of the stream.
    pub fn event(&mut self) -> Event {
        match self.message() {
            ServerMessage::Event(frame) => frame.event,
            other => panic!("expected an event, got {other:?}"),
        }
    }
}

/// Every event of `workspace_id` of `daemon` after the cursor `after`, up to
/// the latest one when the replay was asked for.
pub fn replay(daemon: &Daemon, workspace_id: &str, after: u64) -> Vec<Event> {
    let (mut follower, subscribed) = Follower::subscribe(daemon, workspace_id, after);
    (after..subscribed.latest_seq)
        .map(|_| follower.event())
        .collect()
}
