//! The artifact operations of the service: showing an artifact's metadata,
//! reading its rows by pages and deleting it.
//!
//! # Pages
//!
//! A page is read from the artifact's file on a blocking thread with
//! [`artifact::read_page`](crate::artifact::read_page): an Arrow IPC stream
//! whose first message is the schema, holding the rows from `offset` up to
//! `limit` rows, a limit above [`MAX_PAGE_ROWS`] lowered to it, and the
//! schema alone for an offset at or past the end.
//! A limit of 0 is refused with `invalid_request`.
//! A file that a delete removed between the read of the record and the read
//! of the file answers `unknown_artifact`, as the record would a moment
//! later.
//!
//! # Deleting
//!
//! A delete commits the removal of the record, the Table block's
//! `artifact_available` set to false and the `artifact.deleted` event as one
//! keyed write, and only then unlinks the file, so a record never points at
//! a missing file; a file left by a failed unlink is removed by the sweep at
//! the next start.

use std::io;

use noetaxis_protocol::{
    self as protocol, ArtifactColumn, ArtifactExecution, ArtifactProvenance, ArtifactSource,
    DeleteArtifactResponse, ErrorBody, ErrorCode, IdempotencyKey, ShowArtifactResponse,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::queries::protocol_attribution;
use super::{Service, event_seq, fingerprint, internal, render, store_error};
use crate::artifact::{ArtifactError, MAX_PAGE_ROWS};
use crate::id::ArtifactId;
use crate::store::{self, KeyedWrite};

impl Service {
    /// The metadata of the artifact `artifact_id`.
    pub async fn show_artifact(
        &self,
        artifact_id: &str,
    ) -> Result<ShowArtifactResponse, ErrorBody> {
        let id = parse_artifact_id(artifact_id)?;
        self.blocking(move |store| {
            let artifact = store.artifact(&id).map_err(store_error)?;
            let query = store.query(&artifact.query_id).map_err(store_error)?;
            Ok(ShowArtifactResponse {
                artifact: protocol_artifact(&artifact, &query)?,
            })
        })
        .await
    }

    /// The rows `offset..offset + limit` of the artifact `artifact_id` as an
    /// Arrow IPC stream with the schema first; see "Pages" in the module
    /// documentation.
    pub async fn artifact_page(
        &self,
        artifact_id: &str,
        offset: u64,
        limit: u64,
    ) -> Result<Vec<u8>, ErrorBody> {
        let id = parse_artifact_id(artifact_id)?;
        if limit == 0 {
            return Err(ErrorBody::new(
                ErrorCode::InvalidRequest,
                "the limit of a page must be at least 1",
            ));
        }
        let artifacts = self.queries.artifacts.clone();
        self.blocking(move |store| {
            let artifact = store.artifact(&id).map_err(store_error)?;
            artifacts
                .read_page(
                    &artifact.relative_path,
                    &artifact.batch_rows,
                    offset,
                    limit.min(MAX_PAGE_ROWS),
                )
                .map_err(|error| match error {
                    ArtifactError::Io { source, .. }
                        if source.kind() == io::ErrorKind::NotFound =>
                    {
                        unknown_artifact(id.as_str())
                    }
                    error => internal(format!("artifact {id} cannot be read: {error}")),
                })
        })
        .await
    }

    /// Deletes the artifact `artifact_id` under the idempotency key `key`,
    /// then removes its file; see "Deleting" in the module documentation.
    pub async fn delete_artifact(
        &self,
        artifact_id: &str,
        key: &IdempotencyKey,
    ) -> Result<DeleteArtifactResponse, ErrorBody> {
        let id = parse_artifact_id(artifact_id)?;
        let fingerprint = fingerprint("delete_artifact", json!({ "artifact_id": id.as_str() }));
        let key = key.as_str().to_owned();
        let artifacts = self.queries.artifacts.clone();
        let written = self
            .blocking(move |store| {
                let written = store
                    .delete_artifact_keyed(&id, &key, &fingerprint, |committed| {
                        render(&DeleteArtifactResponse {
                            artifact_id: committed.record.id.as_str().to_owned(),
                            seq: event_seq(committed)?,
                        })
                    })
                    .map_err(store_error)?;
                if let KeyedWrite::Applied { committed, .. } = &written {
                    let artifact = &committed.record;
                    if let Err(error) = artifacts.remove(&artifact.relative_path) {
                        tracing::warn!(
                            artifact_id = %artifact.id,
                            error = %error,
                            "the file of a deleted artifact was not removed"
                        );
                    }
                    tracing::info!(
                        artifact_id = %artifact.id,
                        workspace_id = %artifact.workspace_id,
                        bytes = artifact.byte_size,
                        "artifact deleted"
                    );
                }
                Ok(written)
            })
            .await?;
        self.answer(&written)
    }
}

/// The protocol form of a store artifact produced by `query`, or
/// [`ErrorCode::Internal`] when the JSON the store keeps for it is not of
/// its shape.
///
/// Its provenance names the attribution the artifact keeps, if any, as its
/// agent, the session and the query from the records, and the Agent block
/// whose MCP server made the query as its `origin_block_id`; an artifact
/// recorded before the store kept attributions has none, and its agent is
/// null, and one of a query made outside any Agent block names no block.
pub(super) fn protocol_artifact(
    record: &store::Artifact,
    query: &store::Query,
) -> Result<protocol::Artifact, ErrorBody> {
    let agent = record
        .attribution
        .as_ref()
        .map(|value| protocol_attribution(&format!("artifact {}", record.id), value))
        .transpose()?;
    Ok(protocol::Artifact {
        id: record.id.as_str().to_owned(),
        workspace_id: record.workspace_id.as_str().to_owned(),
        query_id: record.query_id.as_str().to_owned(),
        block_id: query.block_id.as_str().to_owned(),
        content_type: record.content_type.clone(),
        created_at: record.created_at,
        source: stored::<ArtifactSource>(record, "provenance", &record.provenance)?,
        schema: stored::<Vec<ArtifactColumn>>(record, "schema", &record.schema)?,
        row_count: record.row_count,
        byte_size: record.byte_size,
        truncated: record.truncated,
        execution: stored::<ArtifactExecution>(record, "execution", &record.execution)?,
        retention: record.retention.clone(),
        provenance: Some(ArtifactProvenance {
            agent,
            session_id: query.session_id.as_str().to_owned(),
            query_id: record.query_id.as_str().to_owned(),
            origin_block_id: record
                .origin_block_id
                .as_ref()
                .map(|block| block.as_str().to_owned()),
        }),
    })
}

/// The JSON `value` the store keeps in the column `column` of `record`, as
/// `T`.
fn stored<T: DeserializeOwned>(
    record: &store::Artifact,
    column: &str,
    value: &Value,
) -> Result<T, ErrorBody> {
    serde_json::from_value(value.clone()).map_err(|error| {
        internal(format!(
            "the {column} of artifact {} is not of its shape: {error}",
            record.id
        ))
    })
}

/// The artifact ID `text`; a text that is not one names no artifact.
fn parse_artifact_id(text: &str) -> Result<ArtifactId, ErrorBody> {
    ArtifactId::parse(text).map_err(|_| unknown_artifact(text))
}

fn unknown_artifact(id: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::UnknownArtifact,
        format!("no artifact has the ID {id}"),
    )
}
