//! The remote transport: how an enrolled device on another machine reaches
//! and authenticates to the daemon.
//!
//! A daemon started with a remote listener accepts TCP connections on it and
//! speaks TLS on every one of them; there is no plain-text form.
//! Its certificate is self-signed and persists in its state directory, and a
//! client trusts it only by its fingerprint: the SHA-256 digest of the
//! certificate's DER encoding, written as [`FINGERPRINT_HEX_LEN`] lowercase
//! hexadecimal characters.
//! Once the remote listener is listening, the daemon writes its `host:port`
//! on one line to the owner-only file [`REMOTE_ADDRESS_FILE`] in its state
//! directory.
//!
//! A device joins in two steps.
//! An administrator on the daemon's machine issues a short-lived, single-use
//! enrollment token and hands the device an [`EnrollmentPayload`]: one line
//! with the token, the certificate fingerprint and, optionally, the address
//! of the remote listener.
//! The device connects over TLS, accepts the server only if its certificate
//! has the payload's fingerprint, and sends the token to [`ENROLL_PATH`].
//! The answer holds the device's ID and secret, which the device keeps and
//! the daemon never shows again.
//!
//! On the remote listener every request other than [`NEGOTIATE_PATH`] and
//! [`ENROLL_PATH`], and the WebSocket upgrade of the event stream, carries
//! the device credential as `Authorization: Device <device_id>.<secret>`
//! ([`AUTHORIZATION_HEADER`], [`DEVICE_SCHEME`], [`device_authorization`]).
//! The local token is never accepted there, whatever the client's address.
//! A request without a valid credential is refused with `unauthenticated`,
//! a request of a revoked device with `device_revoked`, and the event stream
//! of a device revoked while it is open is closed with the disconnect reason
//! `device_revoked`.
//!
//! The device operations [`DEVICES_PATH`] and [`REVOKE_DEVICE_PATH`] are
//! served on the local listener only, with the local token; an enrolled
//! device can neither list nor revoke devices.
//!
//! [`NEGOTIATE_PATH`]: crate::local::NEGOTIATE_PATH
//! [`AUTHORIZATION_HEADER`]: crate::local::AUTHORIZATION_HEADER

use std::fmt;

use thiserror::Error;

/// The file in the state directory that holds the remote listener's
/// address, `host:port`, on one line; absent when the daemon has no remote
/// listener.
pub const REMOTE_ADDRESS_FILE: &str = "remote-address";

/// The authentication scheme of a device on the remote listener: the value
/// of the `authorization` header is `Device <device_id>.<secret>`.
pub const DEVICE_SCHEME: &str = "Device";

/// The character between the device ID and the secret in a device
/// credential; a device ID never contains it.
pub const DEVICE_CREDENTIAL_SEPARATOR: char = '.';

/// Enrolling a device, `POST` with an
/// [`EnrollRequest`](crate::message::EnrollRequest) body, answered with an
/// [`EnrollResponse`](crate::message::EnrollResponse).
///
/// It is served on the remote listener only and is the one versioned path
/// there that takes no device credential: the enrollment token in the body
/// is the credential.
/// It takes no idempotency key, since the daemon cannot keep an answer that
/// holds a secret; a retry with a used token is refused with
/// `enrollment_token_used`.
pub const ENROLL_PATH: &str = "/v1/devices/enroll";

/// The enrolled devices, `GET` lists them as a
/// [`ListDevicesResponse`](crate::message::ListDevicesResponse).
///
/// It is served on the local listener only, with the local token.
pub const DEVICES_PATH: &str = "/v1/devices";

/// Revoking a device, `POST`, answered with a
/// [`RevokeDeviceResponse`](crate::message::RevokeDeviceResponse).
///
/// It is served on the local listener only, with the local token.
/// It takes no idempotency key: revoking a revoked device changes nothing
/// and answers the device as it stands.
pub const REVOKE_DEVICE_PATH: &str = "/v1/devices/{device_id}/revoke";

/// The length of a certificate fingerprint: the 32 bytes of a SHA-256
/// digest as lowercase hexadecimal.
pub const FINGERPRINT_HEX_LEN: usize = 64;

/// The first field of an [`EnrollmentPayload`], which names what the line
/// is.
pub const ENROLLMENT_PAYLOAD_PREFIX: &str = "noetaxis-enroll";

/// The version of the [`EnrollmentPayload`] grammar this crate writes and
/// reads, its second field.
pub const ENROLLMENT_PAYLOAD_VERSION: u32 = 1;

/// The character between the fields of an [`EnrollmentPayload`]; no field
/// contains it.
pub const ENROLLMENT_PAYLOAD_SEPARATOR: char = '/';

/// The longest enrollment token an [`EnrollmentPayload`] carries, in bytes.
pub const MAX_ENROLLMENT_TOKEN_LEN: usize = 256;

/// [`REVOKE_DEVICE_PATH`] for `device_id`.
pub fn revoke_device_path(device_id: &str) -> String {
    REVOKE_DEVICE_PATH.replace("{device_id}", device_id)
}

/// The value of the `authorization` header for the device `device_id` with
/// `secret`: `Device <device_id>.<secret>`.
pub fn device_authorization(device_id: &str, secret: &str) -> String {
    format!("{DEVICE_SCHEME} {device_id}{DEVICE_CREDENTIAL_SEPARATOR}{secret}")
}

/// The device ID and secret of an `authorization` header value, if it uses
/// [`DEVICE_SCHEME`] and has the form `<device_id>.<secret>`.
///
/// The scheme is matched without regard to case.
/// The credential splits at its first [`DEVICE_CREDENTIAL_SEPARATOR`]; both
/// parts have to be non-empty printable ASCII without spaces.
pub fn device_credential(value: &str) -> Option<DeviceCredential<'_>> {
    let (scheme, credential) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case(DEVICE_SCHEME) {
        return None;
    }
    let (device_id, secret) = credential.split_once(DEVICE_CREDENTIAL_SEPARATOR)?;
    let graphic = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_graphic());
    (graphic(device_id) && graphic(secret)).then_some(DeviceCredential { device_id, secret })
}

/// A device credential as a request presents it.
///
/// Its [`Debug`](fmt::Debug) never shows the secret.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeviceCredential<'a> {
    /// The device's `dev_` ID.
    pub device_id: &'a str,
    /// The device's secret.
    pub secret: &'a str,
}

impl fmt::Debug for DeviceCredential<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCredential")
            .field("device_id", &self.device_id)
            .field("secret", &format_args!("[REDACTED]"))
            .finish()
    }
}

/// Whether `text` is a certificate fingerprint as this protocol writes it:
/// exactly [`FINGERPRINT_HEX_LEN`] lowercase hexadecimal characters.
pub fn is_fingerprint(text: &str) -> bool {
    text.len() == FINGERPRINT_HEX_LEN
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// What a device needs to enroll, as one line an administrator hands it.
///
/// The line is printable ASCII without spaces:
///
/// ```text
/// payload     = "noetaxis-enroll/1/" token "/" fingerprint [ "/" address ]
/// token       = 1 to 256 printable ASCII characters other than "/"
/// fingerprint = 64 lowercase hexadecimal characters
/// address     = host ":" port
/// host        = name / "[" ipv6 "]"
/// name        = 1 or more of ASCII letters, digits, "-" and "."
/// ipv6        = 2 or more of hexadecimal digits, ":" and ".", with a ":"
/// port        = 1 to 65535 in decimal
/// ```
///
/// An IPv6 host is always in brackets, so the port is what follows the last
/// colon.
/// The second field is [`ENROLLMENT_PAYLOAD_VERSION`]; a reader refuses a
/// payload of a version it does not know.
/// Its [`Debug`](fmt::Debug) never shows the token, and no error of
/// [`EnrollmentPayload::parse`] quotes the payload.
#[derive(Clone, PartialEq, Eq)]
pub struct EnrollmentPayload {
    token: String,
    fingerprint: String,
    address: Option<String>,
}

/// Why a text is not a valid [`EnrollmentPayload`]; it never quotes the
/// text, which holds a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum InvalidEnrollmentPayload {
    /// The text is not `noetaxis-enroll/<version>/...` with three or four
    /// fields after the prefix.
    #[error(
        "the enrollment payload is not of the form noetaxis-enroll/1/<token>/<fingerprint>[/<host:port>]"
    )]
    Malformed,
    /// The version field is not one this crate reads.
    #[error("the enrollment payload has a version this client does not read; it reads version 1")]
    UnsupportedVersion,
    /// The token is empty, too long, or not printable ASCII without spaces.
    #[error("the enrollment payload's token is not 1 to 256 printable ASCII characters")]
    InvalidToken,
    /// The fingerprint is not 64 lowercase hexadecimal characters.
    #[error("the enrollment payload's fingerprint is not 64 lowercase hexadecimal characters")]
    InvalidFingerprint,
    /// The address is not `host:port` with a bracketed IPv6 host.
    #[error("the enrollment payload's address is not host:port, with an IPv6 host in brackets")]
    InvalidAddress,
}

impl EnrollmentPayload {
    /// The payload for `token`, the certificate `fingerprint` and, if
    /// given, the remote listener's `address`, if each is valid under the
    /// grammar of [`EnrollmentPayload`].
    pub fn new(
        token: impl Into<String>,
        fingerprint: impl Into<String>,
        address: Option<String>,
    ) -> Result<Self, InvalidEnrollmentPayload> {
        let token = token.into();
        let fingerprint = fingerprint.into();
        if !is_payload_token(&token) {
            return Err(InvalidEnrollmentPayload::InvalidToken);
        }
        if !is_fingerprint(&fingerprint) {
            return Err(InvalidEnrollmentPayload::InvalidFingerprint);
        }
        if address
            .as_deref()
            .is_some_and(|address| !is_address(address))
        {
            return Err(InvalidEnrollmentPayload::InvalidAddress);
        }
        Ok(Self {
            token,
            fingerprint,
            address,
        })
    }

    /// The payload written in `text`, with surrounding ASCII whitespace
    /// ignored.
    pub fn parse(text: &str) -> Result<Self, InvalidEnrollmentPayload> {
        let mut fields = text.trim_ascii().split(ENROLLMENT_PAYLOAD_SEPARATOR);
        let (Some(prefix), Some(version), Some(token), Some(fingerprint)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(InvalidEnrollmentPayload::Malformed);
        };
        let address = fields.next();
        if prefix != ENROLLMENT_PAYLOAD_PREFIX || fields.next().is_some() {
            return Err(InvalidEnrollmentPayload::Malformed);
        }
        if version != ENROLLMENT_PAYLOAD_VERSION.to_string() {
            return Err(InvalidEnrollmentPayload::UnsupportedVersion);
        }
        Self::new(token, fingerprint, address.map(str::to_owned))
    }

    /// The payload as one line, without a line break.
    pub fn encode(&self) -> String {
        let mut line = format!(
            "{ENROLLMENT_PAYLOAD_PREFIX}{ENROLLMENT_PAYLOAD_SEPARATOR}{ENROLLMENT_PAYLOAD_VERSION}\
             {ENROLLMENT_PAYLOAD_SEPARATOR}{}{ENROLLMENT_PAYLOAD_SEPARATOR}{}",
            self.token, self.fingerprint
        );
        if let Some(address) = &self.address {
            line.push(ENROLLMENT_PAYLOAD_SEPARATOR);
            line.push_str(address);
        }
        line
    }

    /// The enrollment token.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The fingerprint of the daemon's certificate, lowercase hexadecimal.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The remote listener's `host:port`, if the payload names it.
    pub fn address(&self) -> Option<&str> {
        self.address.as_deref()
    }
}

impl fmt::Debug for EnrollmentPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollmentPayload")
            .field("token", &format_args!("[REDACTED]"))
            .field("fingerprint", &self.fingerprint)
            .field("address", &self.address)
            .finish()
    }
}

/// Whether `token` is a valid token field of an [`EnrollmentPayload`].
fn is_payload_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_ENROLLMENT_TOKEN_LEN
        && token
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && char::from(byte) != ENROLLMENT_PAYLOAD_SEPARATOR)
}

/// Whether `address` is a valid address field of an [`EnrollmentPayload`]:
/// `host:port` with a name or a bracketed IPv6 host and a port from 1 to
/// 65535.
fn is_address(address: &str) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    let port_valid = !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port != 0);
    let host_valid = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.strip_suffix(']').is_some_and(|ipv6| {
            ipv6.len() >= 2
                && ipv6.contains(':')
                && ipv6
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b':' || byte == b'.')
        }),
        None => {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
        }
    };
    port_valid && host_valid
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINGERPRINT: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    #[test]
    fn device_paths_sit_under_the_v1_prefix_and_fill_their_parameters() {
        for path in [ENROLL_PATH, DEVICES_PATH, REVOKE_DEVICE_PATH] {
            assert!(path.starts_with(&format!("{}/", crate::local::V1_PREFIX)));
        }
        assert_eq!(ENROLL_PATH, "/v1/devices/enroll");
        assert_eq!(DEVICES_PATH, "/v1/devices");
        assert_eq!(
            revoke_device_path("dev_01jfz8m7r1n5c2h3k4p5q6r7sf"),
            "/v1/devices/dev_01jfz8m7r1n5c2h3k4p5q6r7sf/revoke"
        );
        assert_eq!(REMOTE_ADDRESS_FILE, "remote-address");
        assert_ne!(REMOTE_ADDRESS_FILE, crate::local::ADDRESS_FILE);
    }

    #[test]
    fn device_credentials_round_trip_and_hide_the_secret() {
        let value = device_authorization("dev_a", "0123abcd");
        assert_eq!(value, "Device dev_a.0123abcd");
        let credential = device_credential(&value).unwrap();
        assert_eq!(
            credential,
            DeviceCredential {
                device_id: "dev_a",
                secret: "0123abcd"
            }
        );
        assert_eq!(
            device_credential("device dev_a.0123abcd")
                .unwrap()
                .device_id,
            "dev_a"
        );
        assert_eq!(device_credential("Device dev_a.x.y").unwrap().secret, "x.y");
        let shown = format!("{credential:?}");
        assert!(
            shown.contains("dev_a") && !shown.contains("0123abcd"),
            "{shown}"
        );
        for refused in [
            "Bearer dev_a.0123abcd",
            "Device dev_a",
            "Device .0123abcd",
            "Device dev_a.",
            "Device ",
            "Device",
            "Device dev_a.01 23",
            "Device dev\u{e9}.0123",
        ] {
            assert_eq!(device_credential(refused), None, "{refused}");
        }
        assert_eq!(crate::local::bearer_token(&value), None);
    }

    #[test]
    fn fingerprints_are_64_lowercase_hex_characters() {
        assert!(is_fingerprint(FINGERPRINT));
        assert!(!is_fingerprint(&FINGERPRINT.to_uppercase()));
        assert!(!is_fingerprint(&FINGERPRINT[1..]));
        assert!(!is_fingerprint(&format!("{FINGERPRINT}0")));
        assert!(!is_fingerprint(&FINGERPRINT.replace('9', "g")));
        assert!(!is_fingerprint(""));
    }

    #[test]
    fn enrollment_payloads_round_trip_with_and_without_an_address() {
        let token = "enr_01jfz8m7r1n5c2h3k4p5q6r7sg.4f1c9e7a";
        for address in [
            None,
            Some("192.0.2.10:7443"),
            Some("studio.local:7443"),
            Some("[::1]:7443"),
            Some("[2001:db8::7]:65535"),
            Some("[::ffff:192.0.2.1]:1"),
        ] {
            let payload =
                EnrollmentPayload::new(token, FINGERPRINT, address.map(str::to_owned)).unwrap();
            let line = payload.encode();
            assert!(line.bytes().all(|byte| byte.is_ascii_graphic()), "{line}");
            assert!(line.starts_with("noetaxis-enroll/1/"), "{line}");
            let parsed = EnrollmentPayload::parse(&line).unwrap();
            assert_eq!(parsed, payload);
            assert_eq!(parsed.token(), token);
            assert_eq!(parsed.fingerprint(), FINGERPRINT);
            assert_eq!(parsed.address(), address);
            assert_eq!(
                EnrollmentPayload::parse(&format!("  {line}\n")).unwrap(),
                payload
            );
        }
        assert_eq!(
            EnrollmentPayload::new(token, FINGERPRINT, Some("[::1]:7443".to_owned()))
                .unwrap()
                .encode(),
            format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/[::1]:7443")
        );
    }

    #[test]
    fn malformed_enrollment_payloads_are_refused_without_quoting_them() {
        use InvalidEnrollmentPayload::{
            InvalidAddress, InvalidFingerprint, InvalidToken, Malformed, UnsupportedVersion,
        };
        let token = "s3cr3t-token";
        let long = "t".repeat(MAX_ENROLLMENT_TOKEN_LEN + 1);
        let cases = [
            (String::new(), Malformed),
            (format!("noetaxis-enroll/1/{token}"), Malformed),
            (format!("noetaxis-join/1/{token}/{FINGERPRINT}"), Malformed),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/h:1/extra"),
                Malformed,
            ),
            (
                format!("noetaxis-enroll/2/{token}/{FINGERPRINT}"),
                UnsupportedVersion,
            ),
            (
                format!("noetaxis-enroll//{token}/{FINGERPRINT}"),
                UnsupportedVersion,
            ),
            (format!("noetaxis-enroll/1//{FINGERPRINT}"), InvalidToken),
            (
                format!("noetaxis-enroll/1/{long}/{FINGERPRINT}"),
                InvalidToken,
            ),
            (
                format!("noetaxis-enroll/1/s3cr3t token/{FINGERPRINT}"),
                InvalidToken,
            ),
            (format!("noetaxis-enroll/1/{token}/"), InvalidFingerprint),
            (
                format!("noetaxis-enroll/1/{token}/{}", FINGERPRINT.to_uppercase()),
                InvalidFingerprint,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{}", &FINGERPRINT[2..]),
                InvalidFingerprint,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/studio.local"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/studio.local:0"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/studio.local:65536"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/studio.local:+80"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/::1:7443"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/[::1:7443"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/[]:7443"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/:7443"),
                InvalidAddress,
            ),
            (
                format!("noetaxis-enroll/1/{token}/{FINGERPRINT}/user@host:7443"),
                InvalidAddress,
            ),
        ];
        for (text, expected) in cases {
            let refused = EnrollmentPayload::parse(&text).unwrap_err();
            assert_eq!(refused, expected, "{text}");
            assert!(!refused.to_string().contains(token), "{refused}");
        }
        assert_eq!(
            EnrollmentPayload::new(token, FINGERPRINT, Some("[::1]".to_owned())),
            Err(InvalidAddress)
        );
    }

    #[test]
    fn enrollment_payload_debug_never_shows_the_token() {
        let payload =
            EnrollmentPayload::new("s3cr3t-token", FINGERPRINT, Some("h:1".to_owned())).unwrap();
        let shown = format!("{payload:?} {payload:#?}");
        assert!(!shown.contains("s3cr3t"), "{shown}");
        assert!(
            shown.contains(FINGERPRINT) && shown.contains("h:1"),
            "{shown}"
        );
    }
}
