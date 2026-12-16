//! `noetaxis graph import-datactx`, `graph export` and `graph import`: a
//! `.datactx` folder into a graph file, and a graph file out to and back from
//! its portable form.
//!
//! Each command reads and checks all of its input before the graph file is
//! opened or created, so an input that is refused leaves the graph as it was
//! and creates no file.
//!
//! `graph import-datactx` reads only the five files of `graph::datactx` from
//! the folder, never writes into it, and writes one JSON line:
//!
//! ```text
//! {"source":..,"revision":..,"relationships":..,"entities":..,"decisions":..,"glossaryTerms":..}
//! ```
//!
//! `graph export` writes the portable document, `docs/graph-export-format.md`,
//! followed by one newline.
//! `graph import` writes one JSON line:
//!
//! ```text
//! {"source":..,"revisions":..,"decisions":..,"items":..}
//! ```
//!
//! Keys appear in exactly that order, because every object is a struct whose
//! fields serde writes in declaration order.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use noetaxis_core::SourceId;
use noetaxis_core::graph::datactx::{self, DatactxTexts, FileError};
use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::graph::{NodeKind, portable};
use serde::Serialize;

use crate::intelligence::write_document;
use crate::{Failure, read_input};

/// Imports the `.datactx` folder `dir` into the graph file `graph`, bound to
/// `source` or, by default, to the name of the directory that holds `dir`
/// once resolved, and prints its line.
///
/// Every file is read, parsed and checked before the graph file is opened or
/// created; an error of a file names it and the JSON path at fault.
pub fn import_datactx(dir: &Path, source: Option<&str>, graph: &Path) -> Result<(), Failure> {
    if !dir.is_dir() {
        return Err(Failure::input(
            dir,
            "no such directory: give the .datactx folder to import",
        ));
    }
    let source = match source {
        Some(name) => SourceId::new(name),
        None => default_source(dir)?,
    };
    let schema = read_required(dir, datactx::SCHEMA)?;
    let relationships = read_required(dir, datactx::RELATIONSHIPS)?;
    let semantic_model = read_required(dir, datactx::SEMANTIC_MODEL)?;
    let verdicts = read_optional(dir, datactx::VERDICTS)?;
    let glossary = read_optional(dir, datactx::GLOSSARY)?;
    let texts = DatactxTexts {
        schema: &schema,
        relationships: &relationships,
        semantic_model: &semantic_model,
        verdicts: verdicts.as_deref(),
        glossary: glossary.as_deref(),
    };
    let import = datactx::parse_files(&texts)
        .and_then(|files| datactx::build_import(&source, &files))
        .map_err(|error| file_failure(dir, error))?;

    let mut store = GraphStore::create_or_open(graph)?;
    let outcome = store.import_datactx(&import)?;
    let count = |kind: NodeKind| {
        import
            .snapshot
            .nodes
            .iter()
            .filter(|node| node.kind == kind)
            .count()
    };
    write_document(
        &mut io::stdout().lock(),
        &DatactxImportJson {
            source: source.as_str(),
            revision: outcome.revision.number,
            relationships: count(NodeKind::Relationship),
            entities: count(NodeKind::Entity),
            decisions: outcome.decisions.len(),
            glossary_terms: outcome.terms.len(),
        },
    )?;
    Ok(())
}

/// Prints the existing graph file `graph` in its portable form, followed by
/// a newline.
///
/// The document is built in full before anything is written.
pub fn export(graph: &Path) -> Result<(), Failure> {
    let store = GraphStore::open_existing(graph)?;
    let document = portable::to_json(&store.export_portable()?)?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(document.as_bytes())?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

/// Imports the portable document of `file` into the graph file `graph`,
/// which must be empty, and prints its line.
///
/// The document is read and checked in full before the graph file is opened
/// or created; an error of the document names `file` and the JSON path at
/// fault.
pub fn import_portable(file: &Path, graph: &Path) -> Result<(), Failure> {
    let text = read_input(file)?;
    let document = portable::parse(&text).map_err(|error| Failure::unparsable(file, error))?;
    let mut store = GraphStore::create_or_open(graph)?;
    store.import_portable(&document)?;
    write_document(
        &mut io::stdout().lock(),
        &PortableImportJson {
            source: document.source.as_ref().map(SourceId::as_str),
            revisions: document.revisions.len(),
            decisions: document.decisions.len(),
            items: document.items.len(),
        },
    )?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DatactxImportJson<'a> {
    source: &'a str,
    revision: u64,
    relationships: usize,
    entities: usize,
    decisions: usize,
    glossary_terms: usize,
}

#[derive(Serialize)]
struct PortableImportJson<'a> {
    source: Option<&'a str>,
    revisions: usize,
    decisions: usize,
    items: usize,
}

/// The source an import of `dir` is bound to by default: the name of the
/// directory that holds `dir` once resolved.
fn default_source(dir: &Path) -> Result<SourceId, Failure> {
    let resolved = dir
        .canonicalize()
        .map_err(|error| Failure::input(dir, format!("cannot resolve the folder: {error}")))?;
    resolved
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map(SourceId::new)
        .ok_or_else(|| {
            Failure::input(
                dir,
                "the folder is not held by a directory with a UTF-8 name to bind the graph \
                 to; give --source <NAME>",
            )
        })
}

/// The text of the required file `name` of the folder `dir`.
fn read_required(dir: &Path, name: &str) -> Result<String, Failure> {
    let path = dir.join(name);
    if is_missing(&path) {
        return Err(Failure::input(
            &path,
            format!(
                "no such file: a .datactx folder must hold {}, {} and {}",
                datactx::SCHEMA,
                datactx::RELATIONSHIPS,
                datactx::SEMANTIC_MODEL
            ),
        ));
    }
    read_input(&path)
}

/// The text of the optional file `name` of the folder `dir`, or `None` when
/// the folder does not hold it.
fn read_optional(dir: &Path, name: &str) -> Result<Option<String>, Failure> {
    let path = dir.join(name);
    if is_missing(&path) {
        return Ok(None);
    }
    read_input(&path).map(Some)
}

/// Whether nothing, not even a link, exists at `path`; any other error is
/// left for the read to report.
fn is_missing(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    )
}

/// The failure of the file of `error` in the folder `dir`.
fn file_failure(dir: &Path, error: FileError) -> Failure {
    Failure::unparsable(&dir.join(error.file), error.error)
}
