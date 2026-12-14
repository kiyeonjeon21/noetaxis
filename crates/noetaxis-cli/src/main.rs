//! The `noetaxis` command-line interface.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]

use std::io::Write;
use std::process::ExitCode;

use clap::{CommandFactory, Parser};

/// Understand a dataset before querying it.
#[derive(Debug, Parser)]
#[command(name = "noetaxis", version)]
struct Cli {}

fn main() -> ExitCode {
    // `parse` handles `--help` and `--version` itself and exits on invalid arguments.
    let Cli {} = Cli::parse();

    // No command was given, so show what the binary can do.
    let help = Cli::command().render_help();
    match writeln!(std::io::stdout(), "{help}") {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("noetaxis: cannot write help: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_names_the_binary() {
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("noetaxis"));
        assert!(help.contains("--version"));
    }
}
