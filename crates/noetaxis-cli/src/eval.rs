//! `noetaxis eval engine`: the engine evaluation of a dataset directory against
//! a case file.
//!
//! The case file and the glossary are read and parsed before anything is
//! opened, so a file that cannot be read or parsed is one error line,
//! `<file>: <reason>`, and no report.
//! The data files of the dataset directory are then read together in one
//! embedded DuckDB session, prepared as `noetaxis model` prepares them, and
//! every case is graded by the core grader.
//!
//! The report is written to stdout, one line per case, then the full text of
//! every detail that spans several lines, then the summary line:
//!
//! ```text
//! <id>\t<outcome>\t<first line of detail>
//! ...
//!
//! <id>:
//!   <detail, every line indented by two spaces>
//!
//! engine: <passed>/<total> passed (<percent>%)[, <n> failed][, <n> errored]
//! ```
//!
//! Nothing is written to disk and no cached artifact is read, so the same
//! inputs always print the same bytes.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use noetaxis_core::intelligence::{
    EngineCase, SuiteReport, grade, parse_cases, prepare, summary_line,
};

use crate::curation::CurationFiles;
use crate::limits::Limits;
use crate::{Failure, analyze};

/// The extensions of the data files a dataset directory contributes, compared
/// ASCII case-insensitively, as source detection compares them.
const DATA_EXTENSIONS: [&str; 3] = ["csv", "parquet", "json"];

/// Runs the engine evaluation of the data files of `dataset` against the cases
/// of `cases_file`, with the glossary of `glossary` merged into the model, and
/// writes the report to stdout.
///
/// Returns [`Failure::Unpassed`] once the whole report is written when a case
/// failed or could not be graded, and any other failure before the report is
/// written.
/// A reader that closes stdout early does not hide a case that did not pass.
pub fn run_engine(
    dataset: &Path,
    cases_file: &Path,
    glossary: Option<&Path>,
    limits: &Limits,
) -> Result<(), Failure> {
    let cases = read_cases(cases_file)?;
    let curation = CurationFiles {
        verdicts: None,
        glossary: glossary.map(Path::to_path_buf),
    }
    .load()?;
    let sources = data_files(dataset)?;
    let prepared = analyze(&sources, limits, |connection, tables, options| {
        prepare(connection, tables, options, &curation)
    })?;
    let report = grade(&cases, &prepared.relationships, &prepared.model);

    match write_report(&mut io::stdout().lock(), &report) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => return Err(error.into()),
        _ => {}
    }
    if report.failed + report.errored > 0 {
        return Err(Failure::Unpassed);
    }
    Ok(())
}

/// The cases of the case file at `path`.
fn read_cases(path: &Path) -> Result<Vec<EngineCase>, Failure> {
    let text = fs::read_to_string(path)
        .map_err(|error| input_error(path, format!("cannot read the file: {error}")))?;
    parse_cases(&text).map_err(|error| {
        let reason = match error {
            noetaxis_core::Error::Config { field, message } => format!("{field}: {message}"),
            other => other.to_string(),
        };
        input_error(path, reason)
    })
}

/// The paths of the top-level regular files of `dir` whose extension is one of
/// [`DATA_EXTENSIONS`], in ascending file-name order.
///
/// A directory that cannot be read, or that holds no such file, is an error,
/// never an empty dataset.
fn data_files(dir: &Path) -> Result<Vec<String>, Failure> {
    let unreadable =
        |error: io::Error| input_error(dir, format!("cannot read the directory: {error}"));
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if !entry.file_type().map_err(unreadable)?.is_file() {
            continue;
        }
        let name = entry.file_name();
        if has_data_extension(Path::new(&name)) {
            files.push(PathBuf::from(name));
        }
    }
    if files.is_empty() {
        return Err(input_error(dir, "no .csv, .parquet or .json file"));
    }
    files.sort();
    files
        .into_iter()
        .map(|name| {
            let path = dir.join(&name);
            path.to_str().map(str::to_string).ok_or_else(|| {
                input_error(
                    dir,
                    format!("the file name {} is not valid UTF-8", name.display()),
                )
            })
        })
        .collect()
}

/// Whether the extension of `path` is one of [`DATA_EXTENSIONS`].
fn has_data_extension(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        let extension = extension.to_string_lossy();
        DATA_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// The failure of the input at `path`, for `reason`.
fn input_error(path: &Path, reason: impl Into<String>) -> Failure {
    Failure::Input {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

/// Writes the report of the [module documentation](self) to `out`, then
/// flushes it.
fn write_report(out: &mut impl Write, report: &SuiteReport) -> io::Result<()> {
    let mut text = String::new();
    for result in &report.results {
        let first = result.detail.lines().next().unwrap_or_default();
        text.push_str(&format!(
            "{}\t{}\t{first}\n",
            result.id,
            result.outcome.as_str()
        ));
    }
    let verbose: Vec<_> = report
        .results
        .iter()
        .filter(|result| result.detail.contains('\n'))
        .collect();
    if !verbose.is_empty() {
        text.push('\n');
        for result in verbose {
            text.push_str(&format!(
                "{}:\n  {}\n",
                result.id,
                result.detail.replace('\n', "\n  ")
            ));
        }
    }
    text.push('\n');
    text.push_str(&summary_line(report));
    text.push('\n');
    out.write_all(text.as_bytes())?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use noetaxis_core::intelligence::{CaseResult, Outcome};

    fn result(id: &str, outcome: Outcome, detail: &str) -> CaseResult {
        CaseResult {
            id: id.into(),
            outcome,
            detail: detail.into(),
        }
    }

    fn render(report: &SuiteReport) -> String {
        let mut out = Vec::new();
        write_report(&mut out, report).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_report_of_passing_cases_is_one_line_each_and_the_summary() {
        let report = SuiteReport {
            results: vec![
                result("a", Outcome::Pass, ""),
                result("b", Outcome::Pass, ""),
            ],
            passed: 2,
            failed: 0,
            errored: 0,
        };
        assert_eq!(
            render(&report),
            "a\tpass\t\nb\tpass\t\n\nengine: 2/2 passed (100.0%)\n"
        );
    }

    #[test]
    fn a_multi_line_detail_is_cut_in_its_line_and_printed_in_full_below() {
        let report = SuiteReport {
            results: vec![
                result(
                    "m",
                    Outcome::Fail,
                    "compiled but should have been refused:\n    SELECT 1",
                ),
                result("e", Outcome::Error, "relationship case has no \"edge\""),
                result("p", Outcome::Pass, ""),
            ],
            passed: 1,
            failed: 1,
            errored: 1,
        };
        assert_eq!(
            render(&report),
            concat!(
                "m\tfail\tcompiled but should have been refused:\n",
                "e\terror\trelationship case has no \"edge\"\n",
                "p\tpass\t\n",
                "\n",
                "m:\n",
                "  compiled but should have been refused:\n",
                "      SELECT 1\n",
                "\n",
                "engine: 1/3 passed (33.3%), 1 failed, 1 errored\n",
            )
        );
    }

    #[test]
    fn data_extensions_ignore_case_and_other_files_are_left_out() {
        for name in ["a.csv", "b.PARQUET", "c.Json"] {
            assert!(has_data_extension(Path::new(name)), "{name}");
        }
        for name in ["d.tsv", "e.csv.gz", "csv", "f.jsonl"] {
            assert!(!has_data_extension(Path::new(name)), "{name}");
        }
    }
}
