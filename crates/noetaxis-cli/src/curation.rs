//! The curation flags of `noetaxis model`, `resolve` and `metric`: a verdicts
//! file and a glossary file, read and parsed before any source is opened.
//!
//! The core parses the text; this module reads the files and names the file at
//! fault in the error, so a file that cannot be read or parsed is one error line,
//! `<file>: <reason>`, and never an empty curation.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use noetaxis_core::intelligence::{Curation, parse_glossary_document, parse_verdicts};

/// The curation files of one command.
#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
#[command(next_help_heading = "Curation")]
pub struct CurationFiles {
    /// A verdicts file, applied to the inferred relationships before the
    /// semantic model is built.
    ///
    /// It is a JSON object whose optional verdicts maps relationship keys, as
    /// `noetaxis discover` prints them, to "accepted" or "rejected", and whose
    /// optional overrides lists relationships in the form `noetaxis discover`
    /// prints them, added or replacing the inferred one with the same key.
    /// A rejected relationship gives no association, and its columns are no
    /// longer keys.
    #[arg(long, value_name = "FILE")]
    pub verdicts: Option<PathBuf>,

    /// A glossary file, merged into the semantic model after it is built.
    ///
    /// It is a JSON object whose entries is an array of business terms, or a
    /// bare array of them; each entry has a term, a definition, synonyms, a
    /// mapsTo of a table and an optional column, and a confidence from 0 to 1.
    /// An entry of confidence 0.5 or more adds its synonyms, and its definition
    /// as the description when there is none yet, to the entity, dimension or
    /// measure of the table and column it maps to.
    #[arg(long, value_name = "FILE")]
    pub glossary: Option<PathBuf>,
}

impl CurationFiles {
    /// Reads and parses the given files; without a flag the curation is empty.
    pub fn load(&self) -> Result<Curation, CurationError> {
        let verdicts = match &self.verdicts {
            Some(path) => Some(
                parse_verdicts(&read(path)?).map_err(|error| CurationError::parse(path, error))?,
            ),
            None => None,
        };
        let glossary = match &self.glossary {
            Some(path) => parse_glossary_document(&read(path)?)
                .map_err(|error| CurationError::parse(path, error))?,
            None => Vec::new(),
        };
        Ok(Curation { verdicts, glossary })
    }
}

/// The text of the file at `path`.
fn read(path: &Path) -> Result<String, CurationError> {
    fs::read_to_string(path).map_err(|error| CurationError {
        file: path.display().to_string(),
        reason: format!("cannot read the file: {error}"),
    })
}

/// A curation file that cannot be read or parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurationError {
    /// The file as given on the command line.
    file: String,
    /// What is wrong with it.
    reason: String,
}

impl CurationError {
    /// The error of a file at `path` that the core could not parse; a
    /// configuration error names the JSON path at fault.
    fn parse(path: &Path, error: noetaxis_core::Error) -> Self {
        let reason = match error {
            noetaxis_core::Error::Config { field, message } => format!("{field}: {message}"),
            other => other.to_string(),
        };
        Self {
            file: path.display().to_string(),
            reason,
        }
    }
}

impl fmt::Display for CurationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file, self.reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scratch directory of these tests under target/tmp.
    fn scratch_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/noetaxis-cli-curation")
    }

    /// A file of `text` in the scratch directory.
    fn scratch(name: &str, text: &str) -> PathBuf {
        let dir = scratch_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn no_flag_is_an_empty_curation() {
        assert_eq!(
            CurationFiles::default().load().unwrap(),
            Curation::default()
        );
    }

    #[test]
    fn both_files_are_parsed() {
        let files = CurationFiles {
            verdicts: Some(scratch(
                "verdicts.json",
                r#"{"verdicts": {"a.b->c.d": "rejected"}}"#,
            )),
            glossary: Some(scratch(
                "glossary.json",
                r#"{"entries": [{"term": "revenue", "definition": "Money.", "confidence": 0.9}]}"#,
            )),
        };
        let curation = files.load().unwrap();
        assert_eq!(curation.verdicts.unwrap().verdicts.len(), 1);
        assert_eq!(curation.glossary.len(), 1);
        assert_eq!(curation.glossary[0].term, "revenue");
    }

    #[test]
    fn a_malformed_or_missing_file_names_the_file() {
        let bad = scratch(
            "bad-verdicts.json",
            r#"{"verdicts": {"a.b->c.d": "maybe"}}"#,
        );
        let files = CurationFiles {
            verdicts: Some(bad.clone()),
            glossary: None,
        };
        let message = files.load().unwrap_err().to_string();
        assert!(
            message.starts_with(&format!("{}: $.verdicts", bad.display())),
            "{message}"
        );

        let bad = scratch("bad-glossary.json", "{not json");
        let files = CurationFiles {
            verdicts: None,
            glossary: Some(bad.clone()),
        };
        let message = files.load().unwrap_err().to_string();
        assert!(
            message.starts_with(&format!("{}: $: invalid JSON", bad.display())),
            "{message}"
        );
        assert_eq!(message.lines().count(), 1, "{message}");

        let missing = scratch_dir().join("none.json");
        let files = CurationFiles {
            verdicts: None,
            glossary: Some(missing.clone()),
        };
        let message = files.load().unwrap_err().to_string();
        assert!(
            message.starts_with(&format!("{}: cannot read the file", missing.display())),
            "{message}"
        );
        assert!(!missing.exists());
    }
}
