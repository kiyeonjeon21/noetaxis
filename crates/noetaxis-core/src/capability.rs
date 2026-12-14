//! Explicit capability reports.
//!
//! A connector states every [`Capability`] as either [`Support::Supported`] or
//! [`Support::Unsupported`].
//! The report is total by construction: there is no third "unknown" state, and a
//! capability a connector does not mention is unsupported.

use std::fmt;

/// Something a connector or connection may be able to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Capability {
    /// Listing schemas, tables, columns and constraints.
    MetadataDiscovery,
    /// Running a SQL query and returning its rows.
    QueryExecution,
    /// Returning results as a stream of bounded record batches.
    ResultStreaming,
    /// Interrupting a running query from another thread.
    Cancellation,
    /// Modifying data or schema in the source.
    Writes,
    /// Exposing more than one catalog in one connection.
    MultipleCatalogs,
}

impl Capability {
    /// Every capability, in the fixed order reports iterate in.
    pub const ALL: [Self; 6] = [
        Self::MetadataDiscovery,
        Self::QueryExecution,
        Self::ResultStreaming,
        Self::Cancellation,
        Self::Writes,
        Self::MultipleCatalogs,
    ];

    /// A short human-readable name, such as `metadata discovery`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MetadataDiscovery => "metadata discovery",
            Self::QueryExecution => "query execution",
            Self::ResultStreaming => "result streaming",
            Self::Cancellation => "cancellation",
            Self::Writes => "writes",
            Self::MultipleCatalogs => "multiple catalogs",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::MetadataDiscovery => 0,
            Self::QueryExecution => 1,
            Self::ResultStreaming => 2,
            Self::Cancellation => 3,
            Self::Writes => 4,
            Self::MultipleCatalogs => 5,
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a capability is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Support {
    /// The capability is implemented.
    Supported,
    /// The capability is not implemented; using it returns
    /// [`Error::Unsupported`](crate::Error::Unsupported).
    Unsupported,
}

impl fmt::Display for Support {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Supported => "supported",
            Self::Unsupported => "unsupported",
        })
    }
}

/// A total map from every [`Capability`] to its [`Support`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Capabilities {
    support: [Support; Capability::ALL.len()],
}

impl Capabilities {
    /// A report with every capability unsupported.
    pub fn none() -> Self {
        Self {
            support: [Support::Unsupported; Capability::ALL.len()],
        }
    }

    /// A report where exactly `supported` are supported and the rest are not.
    pub fn supporting(supported: &[Capability]) -> Self {
        supported.iter().fold(Self::none(), |report, &capability| {
            report.with(capability, Support::Supported)
        })
    }

    /// The same report with `capability` set to `support`.
    pub fn with(mut self, capability: Capability, support: Support) -> Self {
        self.support[capability.index()] = support;
        self
    }

    /// The support stated for `capability`.
    pub fn get(&self, capability: Capability) -> Support {
        self.support[capability.index()]
    }

    /// Whether `capability` is supported.
    pub fn is_supported(&self, capability: Capability) -> bool {
        self.get(capability) == Support::Supported
    }

    /// Every capability with its support, in the order of [`Capability::ALL`].
    pub fn iter(&self) -> impl Iterator<Item = (Capability, Support)> + '_ {
        Capability::ALL
            .into_iter()
            .map(|capability| (capability, self.get(capability)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_matches_the_fixed_order() {
        for (position, capability) in Capability::ALL.into_iter().enumerate() {
            assert_eq!(capability.index(), position);
        }
    }

    #[test]
    fn report_states_every_capability_explicitly() {
        let report = Capabilities::supporting(&[Capability::MetadataDiscovery]);
        let entries: Vec<_> = report.iter().collect();

        assert_eq!(entries.len(), Capability::ALL.len());
        assert_eq!(
            entries.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            Capability::ALL
        );
        assert_eq!(
            entries[0],
            (Capability::MetadataDiscovery, Support::Supported)
        );
        assert!(
            entries[1..]
                .iter()
                .all(|(_, support)| *support == Support::Unsupported)
        );
    }

    #[test]
    fn with_overrides_a_single_capability() {
        let report = Capabilities::none()
            .with(Capability::Writes, Support::Supported)
            .with(Capability::Writes, Support::Unsupported)
            .with(Capability::Cancellation, Support::Supported);

        assert!(report.is_supported(Capability::Cancellation));
        assert!(!report.is_supported(Capability::Writes));
        assert_eq!(report.get(Capability::QueryExecution), Support::Unsupported);
        assert!(
            Capabilities::none()
                .iter()
                .all(|(_, s)| s == Support::Unsupported)
        );
        assert_eq!(Support::Supported.to_string(), "supported");
        assert_eq!(
            Capability::MultipleCatalogs.to_string(),
            "multiple catalogs"
        );
    }
}
