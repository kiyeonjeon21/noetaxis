//! Source configuration.
//!
//! A credential lives only in a [`Secret`], whose `Debug` and `Serialize` output is
//! the [`REDACTED`] marker, so a configuration can be logged or written out without
//! leaking it.
//! The `location` of a source must not embed a credential either; put it in the
//! credential field instead.

use std::fmt;

use serde::{Serialize, Serializer};

use crate::error::{Error, Result};

/// The text that stands in for a secret value in `Debug` and serialized output.
pub const REDACTED: &str = "[REDACTED]";

/// A credential value that never appears in `Debug` or serialized output.
///
/// `Debug` and `Serialize` are written by hand on purpose: deriving either would
/// expose the value.
/// The only way to read it is [`Secret::expose`].
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    /// Wraps a credential value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The credential value itself.
    ///
    /// Call this only where the value is handed to the driver that needs it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(REDACTED)
    }
}

/// The kind of engine a source is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// A SQLite database file.
    Sqlite,
    /// A local data file, such as a CSV, Parquet or JSON file, read by an embedded
    /// query engine; several of them can be queried together.
    File,
    /// A DuckDB database file.
    DuckDb,
    /// A PostgreSQL server.
    Postgres,
}

impl SourceKind {
    /// The lowercase name of the kind, as used in configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::File => "file",
            Self::DuckDb => "duckdb",
            Self::Postgres => "postgres",
        }
    }
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The configuration of one data source.
///
/// Construct it with [`SourceConfig::new`], which validates it.
#[derive(Debug, Clone, Serialize)]
pub struct SourceConfig {
    name: String,
    kind: SourceKind,
    location: String,
    credential: Option<Secret>,
}

impl SourceConfig {
    /// A validated configuration without a credential.
    ///
    /// `name` is the source name kept verbatim, and `location` is where the source
    /// lives, for example the path of a SQLite file.
    /// Both must be non-empty.
    pub fn new(
        name: impl Into<String>,
        kind: SourceKind,
        location: impl Into<String>,
    ) -> Result<Self> {
        let config = Self {
            name: name.into(),
            kind,
            location: location.into(),
            credential: None,
        };
        config.validate()?;
        Ok(config)
    }

    /// The same configuration with a credential attached.
    pub fn with_credential(mut self, credential: Secret) -> Self {
        self.credential = Some(credential);
        self
    }

    /// Checks that every required field is present.
    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty() {
            return Err(Error::config("name", "a source name must not be empty"));
        }
        if self.location.is_empty() {
            return Err(Error::config(
                "location",
                format!("a {} source needs a location", self.kind),
            ));
        }
        Ok(())
    }

    /// The source name exactly as given.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The engine kind.
    pub fn kind(&self) -> SourceKind {
        self.kind
    }

    /// Where the source lives, such as a file path.
    pub fn location(&self) -> &str {
        &self.location
    }

    /// The credential, if one is configured.
    pub fn credential(&self) -> Option<&Secret> {
        self.credential.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "hunter2-correct-horse";

    #[test]
    fn secret_is_redacted_in_debug_and_serialization() {
        let secret = Secret::new(SECRET);
        let config = SourceConfig::new("shop", SourceKind::Sqlite, "data/shop.db")
            .map(|config| config.with_credential(secret.clone()));
        let config = match config {
            Ok(config) => config,
            Err(error) => panic!("valid configuration rejected: {error}"),
        };

        let secret_debug = format!("{secret:?}");
        assert!(!secret_debug.contains(SECRET));
        assert!(secret_debug.contains(REDACTED));

        let config_debug = format!("{config:?}");
        let config_pretty = format!("{config:#?}");
        assert!(!config_debug.contains(SECRET));
        assert!(!config_pretty.contains(SECRET));
        assert!(config_debug.contains(REDACTED));

        let json = serde_json::to_string(&config).unwrap_or_default();
        assert!(!json.contains(SECRET));
        assert_eq!(
            json,
            r#"{"name":"shop","kind":"sqlite","location":"data/shop.db","credential":"[REDACTED]"}"#
        );
        let secret_json = serde_json::to_string(&secret).unwrap_or_default();
        assert_eq!(secret_json, r#""[REDACTED]""#);

        assert_eq!(config.credential().map(Secret::expose), Some(SECRET));
    }

    #[test]
    fn invalid_configuration_is_a_config_error() {
        let empty_name = SourceConfig::new("", SourceKind::Sqlite, "shop.db");
        assert!(matches!(empty_name, Err(Error::Config { ref field, .. }) if field == "name"));

        let empty_location = SourceConfig::new("shop", SourceKind::Sqlite, "");
        assert!(
            matches!(empty_location, Err(Error::Config { ref field, .. }) if field == "location")
        );
    }

    #[test]
    fn accessors_return_the_values_verbatim() {
        let config = SourceConfig::new("My Shop", SourceKind::Sqlite, "Data/Shop.DB");
        assert!(config.is_ok());
        if let Ok(config) = config {
            assert_eq!(config.name(), "My Shop");
            assert_eq!(config.location(), "Data/Shop.DB");
            assert_eq!(config.kind(), SourceKind::Sqlite);
            assert_eq!(SourceKind::File.as_str(), "file");
            assert!(config.credential().is_none());
            assert!(config.validate().is_ok());
        }
    }

    #[test]
    fn kind_names_agree_in_every_form() {
        let kinds = [
            (SourceKind::Sqlite, "sqlite"),
            (SourceKind::File, "file"),
            (SourceKind::DuckDb, "duckdb"),
            (SourceKind::Postgres, "postgres"),
        ];
        for (kind, name) in kinds {
            assert_eq!(kind.as_str(), name);
            assert_eq!(kind.to_string(), name);
            assert_eq!(
                serde_json::to_string(&kind).unwrap_or_default(),
                format!("\"{name}\"")
            );
        }
    }
}
