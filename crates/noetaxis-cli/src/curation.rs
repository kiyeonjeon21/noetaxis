//! The curation flags of `noetaxis model`, `resolve` and `metric`: a verdicts
//! file and a glossary file, read and parsed before any source is opened.
//!
//! The core parses the text and resolves the overrides of a verdicts file to
//! the tables of the source; this module reads the files and names the file at
//! fault in the error of either step, so a file that cannot be read, parsed or
//! resolved is one error line, `<file>: <reason>`, and never an empty curation.

use std::path::PathBuf;
use std::time::SystemTime;

use clap::Args;
use noetaxis_core::TableMetadata;
use noetaxis_core::intelligence::{
    Curation, GlossaryEntry, ParsedVerdicts, parse_glossary_document, parse_verdicts,
};

use crate::{Failure, read_input};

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
    pub fn load(&self) -> Result<LoadedCuration, Failure> {
        let verdicts = match &self.verdicts {
            Some(path) => Some((
                path.clone(),
                parse_verdicts(&read_input(path)?)
                    .map_err(|error| Failure::unparsable(path, error))?,
            )),
            None => None,
        };
        let glossary = match &self.glossary {
            Some(path) => parse_glossary_document(&read_input(path)?)
                .map_err(|error| Failure::unparsable(path, error))?,
            None => Vec::new(),
        };
        Ok(LoadedCuration { verdicts, glossary })
    }
}

/// The parsed curation files of one command, before the overrides of the
/// verdicts file are resolved to the tables of the source.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LoadedCuration {
    /// The verdicts file as given on the command line, and its parsed document.
    verdicts: Option<(PathBuf, ParsedVerdicts)>,
    /// The glossary entries.
    glossary: Vec<GlossaryEntry>,
}

impl LoadedCuration {
    /// The curation of the source whose tables are `tables`, with every override
    /// resolved among them by bare name and observed at `observed_at`.
    ///
    /// An override that names no table of `tables` is an error naming the
    /// verdicts file and the JSON path of that table name, as a parse error is.
    pub fn resolve(
        self,
        tables: &[&TableMetadata],
        observed_at: SystemTime,
    ) -> Result<Curation, Failure> {
        let verdicts = match self.verdicts {
            Some((path, parsed)) => {
                let ids: Vec<_> = tables.iter().map(|table| table.id.clone()).collect();
                Some(
                    parsed
                        .resolve(&ids, observed_at)
                        .map_err(|error| Failure::unparsable(&path, error))?,
                )
            }
            None => None,
        };
        Ok(Curation {
            verdicts,
            glossary: self.glossary,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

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
            LoadedCuration::default()
        );
        assert_eq!(
            LoadedCuration::default()
                .resolve(&[], SystemTime::UNIX_EPOCH)
                .unwrap(),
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
        let curation = files
            .load()
            .unwrap()
            .resolve(&[], SystemTime::UNIX_EPOCH)
            .unwrap();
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
