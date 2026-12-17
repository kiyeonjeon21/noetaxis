//! `noetaxisd`, the noetaxis daemon.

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

use std::io::{self, Write};
use std::process::ExitCode;

use clap::{CommandFactory, Parser};

/// The noetaxis daemon.
///
/// The daemon has no commands yet: run without arguments, it prints this
/// help and starts nothing.
#[derive(Debug, Parser)]
#[command(name = "noetaxisd", version)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    let help = Cli::command().render_long_help();
    match write!(io::stdout(), "{help}") {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
