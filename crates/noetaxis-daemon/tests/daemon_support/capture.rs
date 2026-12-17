//! A capture of every protocol message a test client exchanges with a
//! `noetaxisd run`, in both directions, for the tests that check that a
//! secret appears in none of them.
//!
//! [`Capture::get`] and [`Capture::post`] send a request through a
//! [`Client`] of `daemon_support` and record the request (its method, path,
//! idempotency key and body) and the response (its status and body).
//! [`Capture::subscribe`] opens an event stream of the daemon, a blocking
//! WebSocket client whose reads wait at most [`DEADLINE`], and records every
//! frame it sends, the subscribe message included, and every text frame it
//! receives.
//! Clones of a capture share its record.
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary that captures includes it
//! with `#[path = "daemon_support/capture.rs"] mod capture_support;` beside
//! `mod daemon_support;` at its root, and uses all of it.

use std::net::TcpStream;
use std::sync::{Arc, Mutex, PoisonError};

use noetaxis_protocol::local::{self, AUTHORIZATION_HEADER, bearer};
use noetaxis_protocol::{Event, ServerMessage, Subscribed};
use serde_json::json;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message as Frame, WebSocket};

use crate::daemon_support::{Client, DEADLINE, Daemon, Reply};

/// Who sent a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The test client.
    ToDaemon,
    /// The daemon.
    FromDaemon,
}

/// One protocol message as it crossed the connection.
#[derive(Clone)]
pub struct Message {
    /// Who sent it.
    pub direction: Direction,
    /// Its text: a request's method, path, idempotency key and body, a
    /// response's status and body, or a WebSocket frame's text.
    pub text: String,
}

/// The record of the messages of one test; see the module documentation.
#[derive(Clone, Default)]
pub struct Capture {
    messages: Arc<Mutex<Vec<Message>>>,
}

impl Capture {
    fn record(&self, direction: Direction, text: String) {
        self.messages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Message { direction, text });
    }

    /// Every message recorded so far, in the order they crossed.
    pub fn messages(&self) -> Vec<Message> {
        self.messages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `GET path` on `client`, recorded.
    pub fn get(&self, client: &mut Client, path: &str) -> Reply {
        self.record(Direction::ToDaemon, format!("GET {path}\n\n"));
        let reply = client.get(path);
        self.record_reply(&reply);
        reply
    }

    /// `POST path` on `client` with the JSON body `body` and, when given,
    /// the idempotency key `key`, recorded.
    pub fn post(&self, client: &mut Client, path: &str, key: Option<&str>, body: &str) -> Reply {
        self.record(
            Direction::ToDaemon,
            format!(
                "POST {path}\nidempotency-key: {}\n\n{body}",
                key.unwrap_or_default()
            ),
        );
        let reply = client.post(path, key, body);
        self.record_reply(&reply);
        reply
    }

    fn record_reply(&self, reply: &Reply) {
        self.record(
            Direction::FromDaemon,
            format!("{}\n\n{}", reply.status, reply.body),
        );
    }

    /// Subscribes to the event stream of `workspace_id` on `daemon` after
    /// the cursor `after`, recording the frames both ways.
    pub fn subscribe(
        &self,
        daemon: &Daemon,
        workspace_id: &str,
        after: u64,
    ) -> (Follower, Subscribed) {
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
        let mut follower = Follower {
            socket,
            capture: self.clone(),
        };
        let subscribe = json!({ "type": "subscribe", "versions": [1], "after": after }).to_string();
        self.record(Direction::ToDaemon, subscribe.clone());
        follower.socket.send(Frame::text(subscribe)).unwrap();
        match follower.message() {
            ServerMessage::Subscribed(subscribed) => (follower, subscribed),
            other => panic!("expected subscribed, got {}", kind(&other)),
        }
    }
}

/// One recorded event stream.
pub struct Follower {
    socket: WebSocket<TcpStream>,
    capture: Capture,
}

impl Follower {
    /// The next server message, recorded.
    pub fn message(&mut self) -> ServerMessage {
        loop {
            match self.socket.read() {
                Ok(Frame::Text(text)) => {
                    self.capture
                        .record(Direction::FromDaemon, text.as_str().to_owned());
                    return serde_json::from_str(text.as_str()).unwrap_or_else(|error| {
                        panic!("a server message that does not parse: {error}")
                    });
                }
                Ok(Frame::Ping(_) | Frame::Pong(_) | Frame::Frame(_)) => {}
                Ok(_) => panic!("expected a text message"),
                Err(error) => panic!("no message within {DEADLINE:?}: {error}"),
            }
        }
    }

    /// The next server message, which must be an event.
    pub fn event(&mut self) -> Event {
        match self.message() {
            ServerMessage::Event(frame) => frame.event,
            other => panic!("expected an event, got {}", kind(&other)),
        }
    }
}

/// The kind of a server message, which a failing test names instead of
/// its text, as the text is what a capture scans for secrets.
fn kind(message: &ServerMessage) -> &'static str {
    match message {
        ServerMessage::Subscribed(_) => "subscribed",
        ServerMessage::Event(_) => "event",
        _ => "another message",
    }
}
