//! The identifiers the daemon mints for what it stores.
//!
//! An ID is `<prefix>_<body>`: the prefix names the kind of entity
//! ([`IdKind::prefix`]), and the body is 26 characters of lowercase Crockford
//! base32 (`0-9` and `a-z` without `i`, `l`, `o` and `u`) encoding 128 bits:
//! the 48-bit Unix time in milliseconds of the mint, then 80 random bits from
//! the operating system's generator.
//! 130 bits of characters carry 128 bits of value, so the first body
//! character is at most `7`.
//!
//! IDs are opaque: nothing reads the time back, and no ID is derived from a
//! name, a path, a client or a device.
//! Only the daemon mints them; parsing accepts an ID that already names an
//! entity, and no constructor takes a caller-chosen string for a new one.
//! That an ID is never reused is the store's guarantee: every minted ID is
//! recorded in a ledger that is never deleted from, and a mint that collides
//! with it is drawn again.
//!
//! The ID of an approval ([`ApprovalId`], `apr_...`) has the same body but
//! is not an [`IdKind`]: the kinds of the store's `minted_ids` ledger are
//! fixed by a check of its first schema step, so the store's `approvals`
//! table, whose rows are never deleted, is the ledger of approval IDs
//! instead ([`APPROVAL_PREFIX`]).

use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

/// The lowercase Crockford base32 alphabet, by digit value.
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// The length of the body of every ID, after `<prefix>_`.
pub const BODY_LEN: usize = 26;

/// The number of random bytes in a minted ID.
const RANDOM_LEN: usize = 10;

/// The prefix of the ID of an approval, which is not an [`IdKind`]; see the
/// module documentation.
pub const APPROVAL_PREFIX: &str = "apr";

/// The kinds of entity the daemon mints IDs for, each with its own prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdKind {
    /// A workspace: `ws`.
    Workspace,
    /// A session: `ses`.
    Session,
    /// A block: `blk`.
    Block,
    /// An event: `evt`.
    Event,
    /// A data source: `src`.
    Source,
    /// A query: `qry`.
    Query,
    /// An artifact: `art`.
    Artifact,
    /// An enrolled device: `dev`.
    Device,
    /// An enrollment token: `enr`.
    Enrollment,
}

impl IdKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 9] = [
        Self::Workspace,
        Self::Session,
        Self::Block,
        Self::Event,
        Self::Source,
        Self::Query,
        Self::Artifact,
        Self::Device,
        Self::Enrollment,
    ];

    /// The prefix of the IDs of this kind.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Workspace => "ws",
            Self::Session => "ses",
            Self::Block => "blk",
            Self::Event => "evt",
            Self::Source => "src",
            Self::Query => "qry",
            Self::Artifact => "art",
            Self::Device => "dev",
            Self::Enrollment => "enr",
        }
    }

    /// The kind whose prefix is `prefix`.
    pub fn from_prefix(prefix: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.prefix() == prefix)
    }

    /// The name of the kind, for a person.
    pub fn name(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Session => "session",
            Self::Block => "block",
            Self::Event => "event",
            Self::Source => "source",
            Self::Query => "query",
            Self::Artifact => "artifact",
            Self::Device => "device",
            Self::Enrollment => "enrollment token",
        }
    }
}

impl fmt::Display for IdKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Everything that can go wrong when parsing or minting an ID.
#[derive(Debug, thiserror::Error)]
pub enum IdError {
    /// The text is not an ID of the expected kind.
    #[error("`{text}` is not {} {kind} ID: {reason}", article(kind))]
    Malformed {
        /// The name of the kind that was expected, such as `workspace` or
        /// `approval`.
        kind: &'static str,
        /// The text that was parsed.
        text: String,
        /// What is wrong with it.
        reason: &'static str,
    },

    /// The operating system's random generator failed.
    #[error("cannot draw random bits for a new ID: {0}")]
    Random(getrandom::Error),

    /// The system clock is before the Unix epoch.
    #[error("cannot mint an ID: the system clock is before 1970")]
    Clock,
}

/// The indefinite article before the name of a kind.
fn article(kind: &str) -> &'static str {
    if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    }
}

/// Mints a new ID of `kind`, as text.
///
/// The store records it in its ledger before using it.
pub(crate) fn mint(kind: IdKind) -> Result<String, IdError> {
    mint_prefixed(kind.prefix())
}

/// Mints a new ID with `prefix`, as text.
fn mint_prefixed(prefix: &str) -> Result<String, IdError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| IdError::Clock)?
        .as_millis();
    let mut random = [0_u8; RANDOM_LEN];
    getrandom::fill(&mut random).map_err(IdError::Random)?;
    Ok(encode(prefix, millis, random))
}

/// `<prefix>_<body>` for the low 48 bits of `millis` and `random`.
fn encode(prefix: &str, millis: u128, random: [u8; RANDOM_LEN]) -> String {
    let mut value = millis & 0xffff_ffff_ffff;
    for byte in random {
        value = (value << 8) | u128::from(byte);
    }
    let mut text = String::with_capacity(prefix.len() + 1 + BODY_LEN);
    text.push_str(prefix);
    text.push('_');
    for index in (0..BODY_LEN).rev() {
        let digit = (value >> (5 * index)) & 0x1f;
        // The mask keeps the digit below 32, the length of the alphabet.
        text.push(char::from(ALPHABET[digit as usize]));
    }
    text
}

/// Checks that `text` is an ID with `expected` as its prefix, of the kind
/// named `kind`.
fn validate(expected: &str, kind: &'static str, text: &str) -> Result<(), IdError> {
    let malformed = |reason| IdError::Malformed {
        kind,
        text: text.to_owned(),
        reason,
    };
    let (prefix, body) = text
        .split_once('_')
        .ok_or_else(|| malformed("it has no `_` after a prefix"))?;
    if prefix != expected {
        let known = IdKind::from_prefix(prefix).is_some() || prefix == APPROVAL_PREFIX;
        return Err(malformed(if known {
            "its prefix names another kind"
        } else {
            "its prefix is unknown"
        }));
    }
    if body.len() != BODY_LEN {
        return Err(malformed("its body is not 26 characters long"));
    }
    if !body.bytes().all(|byte| ALPHABET.contains(&byte)) {
        return Err(malformed(
            "its body is not lowercase Crockford base32 characters",
        ));
    }
    if body.as_bytes()[0] > b'7' {
        return Err(malformed("its body encodes more than 128 bits"));
    }
    Ok(())
}

macro_rules! prefixed_id {
    ($(#[$doc:meta])* $name:ident, $prefix:expr, $kind_name:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// Parses the ID of an existing entity, checking its prefix and
            /// body.
            pub fn parse(text: &str) -> Result<Self, IdError> {
                validate($prefix, $kind_name, text)?;
                Ok(Self(text.to_owned()))
            }

            /// Mints a new ID of this kind.
            ///
            /// The store mints the IDs of what it creates and records them in
            /// its ledger; an ID minted here names nothing until then.
            pub fn mint() -> Result<Self, IdError> {
                mint_prefixed($prefix).map(Self)
            }

            /// The ID as text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            fn from_str(text: &str) -> Result<Self, IdError> {
                Self::parse(text)
            }
        }
    };
}

macro_rules! entity_id {
    ($(#[$doc:meta])* $name:ident, $kind:expr) => {
        prefixed_id!($(#[$doc])* $name, $kind.prefix(), $kind.name());

        impl $name {
            /// The kind of entity this ID names.
            pub const KIND: IdKind = $kind;
        }
    };
}

entity_id!(
    /// The ID of a workspace, `ws_...`.
    WorkspaceId,
    IdKind::Workspace
);
entity_id!(
    /// The ID of a session, `ses_...`.
    SessionId,
    IdKind::Session
);
entity_id!(
    /// The ID of a block, `blk_...`.
    BlockId,
    IdKind::Block
);
entity_id!(
    /// The ID of an event, `evt_...`.
    EventId,
    IdKind::Event
);
entity_id!(
    /// The ID of a data source the daemon registered, `src_...`.
    ///
    /// It names a registered source, unlike the source-qualified identifiers
    /// of `noetaxis_core::ident`, which spell a source's name.
    SourceId,
    IdKind::Source
);
entity_id!(
    /// The ID of a query, one execution of an SQL block, `qry_...`.
    QueryId,
    IdKind::Query
);
entity_id!(
    /// The ID of an artifact, `art_...`.
    ArtifactId,
    IdKind::Artifact
);
entity_id!(
    /// The ID of an enrolled device, `dev_...`.
    DeviceId,
    IdKind::Device
);
entity_id!(
    /// The ID of an enrollment token, `enr_...`, which the token's text
    /// starts with.
    EnrollmentTokenId,
    IdKind::Enrollment
);
prefixed_id!(
    /// The ID of an approval, `apr_...`.
    ///
    /// It is not an [`IdKind`]: the store's `approvals` table, whose rows are
    /// never deleted, is its ledger; see the module documentation.
    ApprovalId,
    APPROVAL_PREFIX,
    "approval"
);

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn each_kind_has_its_own_prefix() {
        let prefixes: Vec<&str> = IdKind::ALL.iter().map(|kind| kind.prefix()).collect();
        assert_eq!(
            prefixes,
            ["ws", "ses", "blk", "evt", "src", "qry", "art", "dev", "enr"]
        );
        let distinct: HashSet<&str> = prefixes.iter().copied().collect();
        assert_eq!(distinct.len(), IdKind::ALL.len());
        for kind in IdKind::ALL {
            assert_eq!(IdKind::from_prefix(kind.prefix()), Some(kind));
            let id = mint(kind).unwrap();
            assert!(id.starts_with(&format!("{}_", kind.prefix())), "{id}");
            assert_eq!(id.len(), kind.prefix().len() + 1 + BODY_LEN, "{id}");
        }
        assert!(WorkspaceId::mint().unwrap().as_str().starts_with("ws_"));
        assert!(SessionId::mint().unwrap().as_str().starts_with("ses_"));
        assert!(BlockId::mint().unwrap().as_str().starts_with("blk_"));
        assert!(EventId::mint().unwrap().as_str().starts_with("evt_"));
        assert!(SourceId::mint().unwrap().as_str().starts_with("src_"));
        assert!(QueryId::mint().unwrap().as_str().starts_with("qry_"));
        assert!(ArtifactId::mint().unwrap().as_str().starts_with("art_"));
        assert!(DeviceId::mint().unwrap().as_str().starts_with("dev_"));
        assert!(
            EnrollmentTokenId::mint()
                .unwrap()
                .as_str()
                .starts_with("enr_")
        );
        // The prefix of an approval is none of the kinds'.
        assert!(!prefixes.contains(&APPROVAL_PREFIX));
        assert_eq!(IdKind::from_prefix(APPROVAL_PREFIX), None);
        let approval = ApprovalId::mint().unwrap();
        assert!(approval.as_str().starts_with("apr_"), "{approval}");
        assert_eq!(approval.as_str().len(), "apr_".len() + BODY_LEN);
        assert_eq!(ApprovalId::parse(approval.as_str()).unwrap(), approval);
    }

    #[test]
    fn many_minted_ids_are_distinct() {
        let ids: HashSet<String> = (0..100_000)
            .map(|_| WorkspaceId::mint().unwrap().to_string())
            .collect();
        assert_eq!(ids.len(), 100_000);
    }

    #[test]
    fn minted_ids_parse_back_to_themselves() {
        let workspace = WorkspaceId::mint().unwrap();
        assert_eq!(WorkspaceId::parse(workspace.as_str()).unwrap(), workspace);
        let session = SessionId::mint().unwrap();
        assert_eq!(session.to_string().parse::<SessionId>().unwrap(), session);
        let block = BlockId::mint().unwrap();
        assert_eq!(BlockId::parse(&block.to_string()).unwrap(), block);
        let event = EventId::mint().unwrap();
        assert_eq!(EventId::parse(event.as_str()).unwrap(), event);
        let approval = ApprovalId::mint().unwrap();
        assert_eq!(
            approval.to_string().parse::<ApprovalId>().unwrap(),
            approval
        );
    }

    #[test]
    fn encoding_puts_time_then_random_bits_in_fixed_width() {
        assert_eq!(
            encode(IdKind::Workspace.prefix(), 0, [0; RANDOM_LEN]),
            "ws_00000000000000000000000000"
        );
        assert_eq!(
            encode(IdKind::Event.prefix(), 0xffff_ffff_ffff, [0xff; RANDOM_LEN]),
            "evt_7zzzzzzzzzzzzzzzzzzzzzzzzz"
        );
        // Bits above the 48th of the time are dropped.
        assert_eq!(
            encode(IdKind::Block.prefix(), 1 << 48, [0; RANDOM_LEN]),
            "blk_00000000000000000000000000"
        );
        assert_eq!(
            encode(IdKind::Session.prefix(), 0, [0, 0, 0, 0, 0, 0, 0, 0, 0, 31]),
            "ses_0000000000000000000000000z"
        );
    }

    #[test]
    fn parse_refuses_another_kind_and_malformed_bodies() {
        let session = SessionId::mint().unwrap();
        assert!(WorkspaceId::parse(session.as_str()).is_err());
        for text in [
            "",
            "ws",
            "ws_",
            "ws-00000000000000000000000000",
            "xx_00000000000000000000000000",
            "ws_0000000000000000000000000",
            "ws_000000000000000000000000000",
            "ws_0000000000000000000000000i",
            "ws_0000000000000000000000000A",
            "ws_80000000000000000000000000",
            "WS_00000000000000000000000000",
        ] {
            assert!(WorkspaceId::parse(text).is_err(), "{text}");
        }
        assert!(WorkspaceId::parse("ws_7zzzzzzzzzzzzzzzzzzzzzzzzz").is_ok());

        let approval = ApprovalId::mint().unwrap();
        let refused = WorkspaceId::parse(approval.as_str()).unwrap_err();
        assert!(
            refused
                .to_string()
                .ends_with("its prefix names another kind"),
            "{refused}"
        );
        let refused = ApprovalId::parse(session.as_str()).unwrap_err();
        assert!(
            refused.to_string().contains("is not an approval ID"),
            "{refused}"
        );
        let refused = EnrollmentTokenId::parse("enr_").unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("is not an enrollment token ID"),
            "{refused}"
        );
        for text in [
            "apr_",
            "apr_0000000000000000000000000",
            "apr_80000000000000000000000000",
            "xx_00000000000000000000000000",
        ] {
            assert!(ApprovalId::parse(text).is_err(), "{text}");
        }
        assert!(ApprovalId::parse("apr_7zzzzzzzzzzzzzzzzzzzzzzzzz").is_ok());
    }
}
