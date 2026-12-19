//! Parses every JSON example of the protocol documents as the protocol type
//! it is marked with, so the documents cannot drift from the types.
//!
//! Every ```` ```json ```` block under `docs/protocol/` must follow a marker
//! comment, with only blank lines between them:
//!
//! - `<!-- example: TypeName -->`: the block parses as `TypeName` and
//!   serializes back to the same JSON value, so a misspelled or missing field
//!   cannot hide behind the rule that unknown fields are ignored;
//! - `<!-- example: TypeName, unknown fields -->`: the block only has to parse,
//!   for the examples that show what a reader ignores or skips.
//!
//! The test fails on an unmarked block, a marker of an unknown type, a marker
//! not followed by a block, an example that does not parse or round-trip, a
//! document without examples (except the index, [`EXEMPT`]) and a type of
//! [`TYPES`] no document shows.

use std::fmt::Debug;
use std::fs;
use std::path::{Path, PathBuf};

use noetaxis_protocol::{
    AgentBlock, AgentPermissionOutcome, AgentPermissionRequest, AgentPermissionResponse,
    AgentQueryRequest, AgentQueryResponse, AgentState, AgentStateReason, AgentTranscriptEntry,
    AgentTranscriptItem, AgentTranscriptResponse, AgentTurnOutcome, AgentTurnResult, Approval,
    ApprovalAction, ApprovalDecider, ApprovalDecision, ApprovalPolicy, ApprovalState, Artifact,
    ArtifactColumn, ArtifactExecution, ArtifactProvenance, ArtifactSource, AttachResponse,
    Attribution, Block, BoundedText, CancelQueryResponse, ClientMessage, CloseSessionResponse,
    ColumnConstraint, CorrectionVerdict, CreateAgentBlockRequest, CreateAgentBlockResponse,
    CreateSessionRequest, CreateSessionResponse, CreateSqlBlockRequest, CreateSqlBlockResponse,
    CreateTerminalRequest, CreateTerminalResponse, CreateWorkspaceRequest, CreateWorkspaceResponse,
    CredentialRef, DecideApprovalRequest, DecideApprovalResponse, DeleteArtifactResponse,
    DetachResponse, Device, DiscoverSourceRequest, DiscoverSourceResponse, EnrollRequest,
    EnrollResponse, ErrorBody, Event, ExecuteBlockResponse, ExecutionState, GraphEndpoint,
    GraphRelationship, GraphTable, InvalidLineReason, KnowledgeItem, ListApprovalsResponse,
    ListDevicesResponse, ListSessionsResponse, ListSourcesResponse, ListWorkspacesResponse,
    NegotiateRequest, NegotiateResponse, ProposeCorrectionRequest, ProposeCorrectionResponse,
    Query, QueryPolicy, RegisterSourceRequest, RegisterSourceResponse, RemoveSourceResponse,
    RenameWorkspaceRequest, RenameWorkspaceResponse, ResizeTerminalRequest, ResizeTerminalResponse,
    ResolveTermsRequest, ResolveTermsResponse, ResumeAgentBlockRequest, ResumeAgentBlockResponse,
    RevokeDeviceResponse, SchemaColumn, SchemaTable, SemanticDimension, SemanticEntity,
    SemanticMeasure, SemanticModelResponse, SendAgentMessageRequest, SendAgentMessageResponse,
    ServerMessage, Session, ShowAgentBlockResponse, ShowApprovalPolicyResponse,
    ShowApprovalResponse, ShowArtifactResponse, ShowQueryPolicyResponse, ShowQueryResponse,
    ShowSourceResponse, ShowTerminalResponse, ShowWorkspaceResponse, SignalTerminalRequest,
    SignalTerminalResponse, Snapshot, Source, SourceCredential, SourceGraph, SourceSchemaResponse,
    StatementRoute, TermMatch, TermTarget, Terminal, TerminalCell, TerminalCellStyle,
    TerminalClientMessage, TerminalColor, TerminalCursor, TerminalDrop, TerminalEnvVar,
    TerminalExitReason, TerminalExitStatus, TerminalInputRequest, TerminalInputResponse,
    TerminalScreen, TerminalServerMessage, TerminalSignal, TerminalSize, TerminalSnapshotResponse,
    TerminalState, ValidateStatementRequest, ValidateStatementResponse, VerifiedKnowledgeResponse,
    Workspace,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The documents that may hold no example: the index, which only points at
/// the versions.
const EXEMPT: &[&str] = &["README.md"];

/// How an example is checked.
#[derive(Clone, Copy)]
enum Check {
    /// Parses and serializes back to the same JSON value.
    RoundTrip,
    /// Parses.
    Parse,
}

type Checker = fn(&str, Check) -> Result<(), String>;

/// Every type an example may be marked with; each must be shown at least once.
const TYPES: &[(&str, Checker)] = &[
    ("NegotiateRequest", check::<NegotiateRequest>),
    ("NegotiateResponse", check::<NegotiateResponse>),
    ("ErrorBody", check::<ErrorBody>),
    ("Workspace", check::<Workspace>),
    ("Session", check::<Session>),
    ("Block", check::<Block>),
    ("Snapshot", check::<Snapshot>),
    ("ListWorkspacesResponse", check::<ListWorkspacesResponse>),
    ("ShowWorkspaceResponse", check::<ShowWorkspaceResponse>),
    ("CreateWorkspaceRequest", check::<CreateWorkspaceRequest>),
    ("CreateWorkspaceResponse", check::<CreateWorkspaceResponse>),
    ("RenameWorkspaceRequest", check::<RenameWorkspaceRequest>),
    ("RenameWorkspaceResponse", check::<RenameWorkspaceResponse>),
    ("ListSessionsResponse", check::<ListSessionsResponse>),
    ("CreateSessionRequest", check::<CreateSessionRequest>),
    ("CreateSessionResponse", check::<CreateSessionResponse>),
    ("CloseSessionResponse", check::<CloseSessionResponse>),
    ("AttachResponse", check::<AttachResponse>),
    ("DetachResponse", check::<DetachResponse>),
    ("Source", check::<Source>),
    ("CredentialRef", check::<CredentialRef>),
    ("SourceCredential", check::<SourceCredential>),
    ("GraphTable", check::<GraphTable>),
    ("GraphEndpoint", check::<GraphEndpoint>),
    ("GraphRelationship", check::<GraphRelationship>),
    ("SourceGraph", check::<SourceGraph>),
    ("RegisterSourceRequest", check::<RegisterSourceRequest>),
    ("RegisterSourceResponse", check::<RegisterSourceResponse>),
    ("ListSourcesResponse", check::<ListSourcesResponse>),
    ("ShowSourceResponse", check::<ShowSourceResponse>),
    ("RemoveSourceResponse", check::<RemoveSourceResponse>),
    ("DiscoverSourceRequest", check::<DiscoverSourceRequest>),
    ("DiscoverSourceResponse", check::<DiscoverSourceResponse>),
    ("ColumnConstraint", check::<ColumnConstraint>),
    ("SchemaColumn", check::<SchemaColumn>),
    ("SchemaTable", check::<SchemaTable>),
    ("SourceSchemaResponse", check::<SourceSchemaResponse>),
    ("SemanticDimension", check::<SemanticDimension>),
    ("SemanticMeasure", check::<SemanticMeasure>),
    ("SemanticEntity", check::<SemanticEntity>),
    ("SemanticModelResponse", check::<SemanticModelResponse>),
    ("ResolveTermsRequest", check::<ResolveTermsRequest>),
    ("TermTarget", check::<TermTarget>),
    ("TermMatch", check::<TermMatch>),
    ("ResolveTermsResponse", check::<ResolveTermsResponse>),
    (
        "ValidateStatementRequest",
        check::<ValidateStatementRequest>,
    ),
    ("StatementRoute", check::<StatementRoute>),
    (
        "ValidateStatementResponse",
        check::<ValidateStatementResponse>,
    ),
    ("KnowledgeItem", check::<KnowledgeItem>),
    (
        "VerifiedKnowledgeResponse",
        check::<VerifiedKnowledgeResponse>,
    ),
    ("CreateSqlBlockRequest", check::<CreateSqlBlockRequest>),
    ("CreateSqlBlockResponse", check::<CreateSqlBlockResponse>),
    ("ExecutionState", check::<ExecutionState>),
    ("Query", check::<Query>),
    ("ExecuteBlockResponse", check::<ExecuteBlockResponse>),
    ("ShowQueryResponse", check::<ShowQueryResponse>),
    ("CancelQueryResponse", check::<CancelQueryResponse>),
    ("Attribution", check::<Attribution>),
    ("AgentQueryRequest", check::<AgentQueryRequest>),
    ("AgentQueryResponse", check::<AgentQueryResponse>),
    ("QueryPolicy", check::<QueryPolicy>),
    ("ShowQueryPolicyResponse", check::<ShowQueryPolicyResponse>),
    ("ApprovalState", check::<ApprovalState>),
    ("ApprovalAction", check::<ApprovalAction>),
    ("ApprovalDecider", check::<ApprovalDecider>),
    ("CorrectionVerdict", check::<CorrectionVerdict>),
    ("Approval", check::<Approval>),
    (
        "ProposeCorrectionRequest",
        check::<ProposeCorrectionRequest>,
    ),
    (
        "ProposeCorrectionResponse",
        check::<ProposeCorrectionResponse>,
    ),
    ("ListApprovalsResponse", check::<ListApprovalsResponse>),
    ("ShowApprovalResponse", check::<ShowApprovalResponse>),
    ("ApprovalDecision", check::<ApprovalDecision>),
    ("DecideApprovalRequest", check::<DecideApprovalRequest>),
    ("DecideApprovalResponse", check::<DecideApprovalResponse>),
    ("ApprovalPolicy", check::<ApprovalPolicy>),
    (
        "ShowApprovalPolicyResponse",
        check::<ShowApprovalPolicyResponse>,
    ),
    ("ArtifactProvenance", check::<ArtifactProvenance>),
    ("ArtifactSource", check::<ArtifactSource>),
    ("ArtifactColumn", check::<ArtifactColumn>),
    ("ArtifactExecution", check::<ArtifactExecution>),
    ("Artifact", check::<Artifact>),
    ("ShowArtifactResponse", check::<ShowArtifactResponse>),
    ("DeleteArtifactResponse", check::<DeleteArtifactResponse>),
    ("Device", check::<Device>),
    ("EnrollRequest", check::<EnrollRequest>),
    ("EnrollResponse", check::<EnrollResponse>),
    ("ListDevicesResponse", check::<ListDevicesResponse>),
    ("RevokeDeviceResponse", check::<RevokeDeviceResponse>),
    ("TerminalState", check::<TerminalState>),
    ("TerminalExitStatus", check::<TerminalExitStatus>),
    ("TerminalExitReason", check::<TerminalExitReason>),
    ("TerminalSignal", check::<TerminalSignal>),
    ("TerminalSize", check::<TerminalSize>),
    ("TerminalDrop", check::<TerminalDrop>),
    ("Terminal", check::<Terminal>),
    ("TerminalEnvVar", check::<TerminalEnvVar>),
    ("CreateTerminalRequest", check::<CreateTerminalRequest>),
    ("CreateTerminalResponse", check::<CreateTerminalResponse>),
    ("ShowTerminalResponse", check::<ShowTerminalResponse>),
    ("TerminalInputRequest", check::<TerminalInputRequest>),
    ("TerminalInputResponse", check::<TerminalInputResponse>),
    ("ResizeTerminalRequest", check::<ResizeTerminalRequest>),
    ("ResizeTerminalResponse", check::<ResizeTerminalResponse>),
    ("SignalTerminalRequest", check::<SignalTerminalRequest>),
    ("SignalTerminalResponse", check::<SignalTerminalResponse>),
    ("TerminalColor", check::<TerminalColor>),
    ("TerminalCellStyle", check::<TerminalCellStyle>),
    ("TerminalCell", check::<TerminalCell>),
    ("TerminalCursor", check::<TerminalCursor>),
    ("TerminalScreen", check::<TerminalScreen>),
    (
        "TerminalSnapshotResponse",
        check::<TerminalSnapshotResponse>,
    ),
    ("AgentState", check::<AgentState>),
    ("AgentStateReason", check::<AgentStateReason>),
    ("AgentTurnOutcome", check::<AgentTurnOutcome>),
    ("AgentTurnResult", check::<AgentTurnResult>),
    ("AgentBlock", check::<AgentBlock>),
    ("BoundedText", check::<BoundedText>),
    ("AgentTranscriptEntry", check::<AgentTranscriptEntry>),
    ("AgentPermissionOutcome", check::<AgentPermissionOutcome>),
    ("InvalidLineReason", check::<InvalidLineReason>),
    ("AgentTranscriptItem", check::<AgentTranscriptItem>),
    ("CreateAgentBlockRequest", check::<CreateAgentBlockRequest>),
    (
        "CreateAgentBlockResponse",
        check::<CreateAgentBlockResponse>,
    ),
    ("ShowAgentBlockResponse", check::<ShowAgentBlockResponse>),
    ("SendAgentMessageRequest", check::<SendAgentMessageRequest>),
    (
        "SendAgentMessageResponse",
        check::<SendAgentMessageResponse>,
    ),
    ("ResumeAgentBlockRequest", check::<ResumeAgentBlockRequest>),
    (
        "ResumeAgentBlockResponse",
        check::<ResumeAgentBlockResponse>,
    ),
    ("AgentTranscriptResponse", check::<AgentTranscriptResponse>),
    ("AgentPermissionRequest", check::<AgentPermissionRequest>),
    ("AgentPermissionResponse", check::<AgentPermissionResponse>),
    ("Event", check::<Event>),
    ("ClientMessage", check::<ClientMessage>),
    ("ServerMessage", check::<ServerMessage>),
    ("TerminalClientMessage", check::<TerminalClientMessage>),
    ("TerminalServerMessage", check::<TerminalServerMessage>),
];

fn check<T>(text: &str, how: Check) -> Result<(), String>
where
    T: DeserializeOwned + Serialize + Debug,
{
    let parsed: T =
        serde_json::from_str(text).map_err(|error| format!("does not parse: {error}"))?;
    if let Check::RoundTrip = how {
        let written = serde_json::to_value(&parsed).map_err(|error| error.to_string())?;
        let example: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if written != example {
            return Err(format!(
                "does not serialize back to itself; the type writes {written}"
            ));
        }
    }
    Ok(())
}

/// An example found in a document.
struct Example {
    line: usize,
    type_name: String,
    check: Check,
    text: String,
}

fn protocol_docs() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol")
}

/// The marker on `line`, as its type name and check, if the line is one.
fn marker(line: &str) -> Option<(String, Check)> {
    let inner = line
        .trim()
        .strip_prefix("<!-- example:")?
        .strip_suffix("-->")?
        .trim();
    Some(match inner.strip_suffix(", unknown fields") {
        Some(name) => (name.trim().to_owned(), Check::Parse),
        None => (inner.to_owned(), Check::RoundTrip),
    })
}

/// The marked examples of `text`, or the problems of its markers and blocks.
fn examples(text: &str, problems: &mut Vec<String>) -> Vec<Example> {
    let mut found = Vec::new();
    let mut pending: Option<(usize, String, Check)> = None;
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line));
    while let Some((number, line)) = lines.next() {
        let trimmed = line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            let mut body = Vec::new();
            let mut closed = false;
            for (_, inner) in lines.by_ref() {
                if inner.trim() == "```" {
                    closed = true;
                    break;
                }
                body.push(inner);
            }
            if !closed {
                problems.push(format!("line {number}: the code block is never closed"));
            }
            if fence.trim() == "json" {
                match pending.take() {
                    Some((_, type_name, check)) => found.push(Example {
                        line: number,
                        type_name,
                        check,
                        text: body.join("\n"),
                    }),
                    None => problems.push(format!(
                        "line {number}: a json block without an `<!-- example: Type -->` marker"
                    )),
                }
            } else if let Some((marker_line, _, _)) = pending.take() {
                problems.push(format!(
                    "line {marker_line}: the marker is followed by a `{}` block, not a json one",
                    fence.trim()
                ));
            }
        } else if let Some((type_name, check)) = marker(trimmed) {
            if let Some((marker_line, _, _)) = pending.replace((number, type_name, check)) {
                problems.push(format!(
                    "line {marker_line}: the marker is not followed by a json block"
                ));
            }
        } else if !trimmed.is_empty()
            && let Some((marker_line, _, _)) = pending.take()
        {
            problems.push(format!(
                "line {marker_line}: the marker is not followed by a json block"
            ));
        }
    }
    if let Some((marker_line, _, _)) = pending {
        problems.push(format!(
            "line {marker_line}: the marker is not followed by a json block"
        ));
    }
    found
}

#[test]
fn every_protocol_document_example_parses_as_its_marked_type() {
    let dir = protocol_docs();
    let mut documents: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    documents.sort();
    assert!(
        documents.iter().any(|path| path.ends_with("v1.md")),
        "{} holds no v1.md",
        dir.display()
    );

    let mut problems = Vec::new();
    let mut shown = std::collections::BTreeSet::new();
    let mut total = 0;
    for path in &documents {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(path).unwrap();
        let mut document_problems = Vec::new();
        let found = examples(&text, &mut document_problems);
        if found.is_empty() && !EXEMPT.contains(&name.as_str()) {
            document_problems.push("the document holds no example".to_owned());
        }
        for example in &found {
            match TYPES
                .iter()
                .find(|(type_name, _)| *type_name == example.type_name)
            {
                None => document_problems.push(format!(
                    "line {}: the marker names `{}`, which is not a protocol type of this test",
                    example.line, example.type_name
                )),
                Some((type_name, checker)) => {
                    shown.insert(*type_name);
                    if let Err(error) = checker(&example.text, example.check) {
                        document_problems.push(format!(
                            "line {}: the `{type_name}` example {error}",
                            example.line
                        ));
                    }
                }
            }
        }
        total += found.len();
        problems.extend(
            document_problems
                .into_iter()
                .map(|problem| format!("{name}: {problem}")),
        );
    }
    for (type_name, _) in TYPES {
        if !shown.contains(type_name) {
            problems.push(format!("no document shows an example of `{type_name}`"));
        }
    }
    assert!(
        problems.is_empty(),
        "protocol document examples:\n{}",
        problems.join("\n")
    );
    assert!(total >= TYPES.len());
}

#[test]
fn the_example_scanner_reports_every_kind_of_problem() {
    let mut problems = Vec::new();
    let text = "\
<!-- example: Workspace -->

```json
{}
```

```json
{}
```

<!-- example: Event -->
Some prose.

<!-- example: Event -->
```sh
noetaxis daemon follow
```

```text
<!-- example: Session -->
```

<!-- example: ErrorBody, unknown fields -->
```json
{\"code\": \"x\", \"message\": \"y\", \"z\": 1}
```
<!-- example: Session -->
";
    let found = examples(text, &mut problems);
    assert_eq!(
        found
            .iter()
            .map(|example| (example.line, example.type_name.as_str()))
            .collect::<Vec<_>>(),
        [(3, "Workspace"), (24, "ErrorBody")]
    );
    assert!(matches!(found[1].check, Check::Parse));
    assert_eq!(
        problems,
        [
            "line 7: a json block without an `<!-- example: Type -->` marker",
            "line 11: the marker is not followed by a json block",
            "line 14: the marker is followed by a `sh` block, not a json one",
            "line 27: the marker is not followed by a json block",
        ]
    );
    assert!(check::<Workspace>("{}", Check::Parse).is_err());
    assert!(
        check::<ErrorBody>(
            r#"{"code": "internal", "message": "m", "extra": 1}"#,
            Check::RoundTrip
        )
        .is_err()
    );
    assert!(
        check::<ErrorBody>(
            r#"{"code": "internal", "message": "m", "extra": 1}"#,
            Check::Parse
        )
        .is_ok()
    );
}
