//! Protocol versions and how a client and the daemon agree on one.
//!
//! A client offers the versions it speaks, the daemon answers with the one it
//! chose, and a client that offers none the daemon speaks is refused with
//! [`ErrorCode::UnsupportedVersion`] and the versions the daemon does speak.
//! [`negotiate`] is that choice, the same on both sides.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::error::{ErrorBody, ErrorCode};

/// A protocol version number.
pub type ProtocolVersion = u32;

/// The version this crate describes.
pub const PROTOCOL_VERSION: ProtocolVersion = 1;

/// Every version this crate speaks, oldest first.
pub const SUPPORTED_VERSIONS: &[ProtocolVersion] = &[PROTOCOL_VERSION];

/// A client's offer: the body of a negotiation request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiateRequest {
    /// The versions the client speaks, in any order.
    pub versions: Vec<ProtocolVersion>,
}

/// The daemon's answer to an offer it accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiateResponse {
    /// The version the client and the daemon use from now on.
    pub version: ProtocolVersion,
}

/// An offer that shares no version with the versions spoken.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("none of the offered protocol versions {offered:?} is supported; supported: {supported:?}")]
pub struct UnsupportedVersion {
    /// The versions offered.
    pub offered: Vec<ProtocolVersion>,
    /// The versions that are spoken.
    pub supported: Vec<ProtocolVersion>,
}

impl UnsupportedVersion {
    /// The structured error that answers the offer.
    pub fn to_error_body(&self) -> ErrorBody {
        ErrorBody::new(ErrorCode::UnsupportedVersion, self.to_string())
            .with_supported_versions(self.supported.clone())
    }
}

/// Chooses the highest version both in `offered` and in `supported`, or
/// refuses an offer that shares none.
pub fn negotiate(
    offered: &[ProtocolVersion],
    supported: &[ProtocolVersion],
) -> Result<ProtocolVersion, UnsupportedVersion> {
    offered
        .iter()
        .copied()
        .filter(|version| supported.contains(version))
        .max()
        .ok_or_else(|| UnsupportedVersion {
            offered: offered.to_vec(),
            supported: supported.to_vec(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_that_includes_version_1_gets_version_1() {
        assert_eq!(negotiate(&[1], SUPPORTED_VERSIONS), Ok(1));
        assert_eq!(negotiate(&[0, 1, 7], SUPPORTED_VERSIONS), Ok(1));
        assert_eq!(negotiate(&[7, 1], SUPPORTED_VERSIONS), Ok(PROTOCOL_VERSION));
    }

    #[test]
    fn the_highest_common_version_is_chosen() {
        assert_eq!(negotiate(&[1, 2, 3], &[1, 2]), Ok(2));
        assert_eq!(negotiate(&[2, 1], &[1, 2, 3]), Ok(2));
    }

    #[test]
    fn an_offer_of_only_unsupported_versions_is_refused_with_the_supported_ones() {
        for offered in [&[][..], &[0], &[2, 3]] {
            let refused = negotiate(offered, SUPPORTED_VERSIONS).unwrap_err();
            assert_eq!(refused.offered, offered);
            assert_eq!(refused.supported, SUPPORTED_VERSIONS);
            let body = refused.to_error_body();
            assert_eq!(body.code, ErrorCode::UnsupportedVersion);
            assert_eq!(body.supported_versions.as_deref(), Some(SUPPORTED_VERSIONS));
            let wire = serde_json::to_value(&body).unwrap();
            assert_eq!(wire["code"], "unsupported_version");
            assert_eq!(wire["supported_versions"], serde_json::json!([1]));
        }
    }

    #[test]
    fn negotiation_messages_ignore_unknown_fields() {
        let request: NegotiateRequest =
            serde_json::from_str(r#"{"versions": [1, 2], "client": "x", "extra": {"a": 1}}"#)
                .unwrap();
        assert_eq!(request.versions, [1, 2]);
        let response: NegotiateResponse =
            serde_json::from_str(r#"{"version": 1, "server": "noetaxisd"}"#).unwrap();
        assert_eq!(response.version, 1);
    }
}
