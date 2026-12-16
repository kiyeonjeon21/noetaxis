//! The resource limit flags of `noetaxis query`, and the row budget of the
//! commands that profile.
//!
//! Every value is parsed by a typed value parser, so an invalid one, such as a
//! zero row count, a non-numeric timeout or a malformed memory size, is a usage
//! error that clap reports, with exit status 2, before any source is opened.
//!
//! The flags build the [`QueryOptions`] every engine honors and the
//! [`DuckDbLimits`] of an embedded DuckDB session.
//! Without any flag the options are [`QueryOptions::default`] and the DuckDB
//! session keeps [`DuckDbLimits::default`], so nothing changes.
//! `--row-budget` builds the [`ProfileOptions`] of profiling, which are
//! [`ProfileOptions::default`] without it.

use std::num::{IntErrorKind, NonZeroU64, NonZeroUsize, ParseIntError};
use std::str::FromStr;
use std::time::Duration;

use clap::Args;
use noetaxis_core::QueryOptions;
use noetaxis_core::duckdb::DuckDbLimits;
use noetaxis_core::intelligence::{DEFAULT_ROW_BUDGET, ProfileOptions};

/// The flag that sets the DuckDB memory limit.
pub const DUCKDB_MEMORY_LIMIT_FLAG: &str = "--duckdb-memory-limit";

/// The flag that sets the DuckDB thread count.
pub const DUCKDB_THREADS_FLAG: &str = "--duckdb-threads";

/// The resource limits of one query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Args)]
#[command(next_help_heading = "Limits")]
pub struct Limits {
    /// The most rows one batch read from the engine holds, a whole number of
    /// rows of at least 1.
    ///
    /// It bounds the memory a batch takes, and a query that succeeds prints the
    /// same rows at any N.
    /// On SQLite, though, a column's type comes from the first batch, so a column
    /// whose first batch holds only NULL, or a storage class that a later row
    /// does not share, can fail the query with a smaller N.
    #[arg(
        long,
        value_name = "N",
        value_parser = positive::<NonZeroUsize>,
        default_value_t = QueryOptions::DEFAULT_MAX_BATCH_ROWS
    )]
    pub max_batch_rows: NonZeroUsize,

    /// The most rows the result may print, a whole number of rows of at least 1;
    /// by default there is no row limit.
    ///
    /// A result with more rows prints exactly N rows, then reports the row limit
    /// on stderr and exits with status 3.
    #[arg(long, value_name = "N", value_parser = positive::<NonZeroUsize>)]
    pub max_rows: Option<NonZeroUsize>,

    /// The longest the query may run, in milliseconds, at least 1; by default
    /// there is no statement timeout.
    ///
    /// On SQLite and DuckDB the time counts from the start of the query until its
    /// last row is printed.
    /// On PostgreSQL the server times each fetch of --max-batch-rows rows on its
    /// own, so a result fetched in several batches can run longer in total.
    /// A query that runs past the timeout is stopped, reports the statement
    /// timeout on stderr and exits with status 4.
    #[arg(long, value_name = "MS", value_parser = positive::<NonZeroU64>)]
    pub statement_timeout_ms: Option<NonZeroU64>,

    /// The most memory embedded DuckDB may use, such as 512MiB or 2GB; 4GiB by
    /// default.
    ///
    /// SIZE is a whole number followed by a unit, in any case: B, KB, MB or GB,
    /// which count by 1000, or KiB, MiB or GiB, which count by 1024, as DuckDB
    /// reads them.
    /// DuckDB cannot spill to disk here, so a query that needs more memory fails.
    /// Refused for SQLite and PostgreSQL sources, which do not run on DuckDB.
    #[arg(long, value_name = "SIZE", value_parser = memory_size)]
    pub duckdb_memory_limit: Option<NonZeroU64>,

    /// The most threads embedded DuckDB runs a query on, a whole number of at
    /// least 1; 4 by default.
    ///
    /// Refused for SQLite and PostgreSQL sources, which do not run on DuckDB.
    #[arg(long, value_name = "N", value_parser = positive::<NonZeroUsize>)]
    pub duckdb_threads: Option<NonZeroUsize>,
}

impl Limits {
    /// The options every engine runs the query with.
    ///
    /// Without `--max-rows` and `--statement-timeout-ms` they bound only the
    /// batch size, which is [`QueryOptions::default`] unless `--max-batch-rows`
    /// is given.
    pub fn query_options(&self) -> QueryOptions {
        let mut options = QueryOptions::with_max_batch_rows(self.max_batch_rows);
        if let Some(max_rows) = self.max_rows {
            options = options.max_rows(max_rows);
        }
        if let Some(timeout) = self.statement_timeout_ms {
            options = options.statement_timeout(Duration::from_millis(timeout.get()));
        }
        options
    }

    /// The limits of an embedded DuckDB session, or `None` when no `--duckdb-*`
    /// flag is given.
    ///
    /// A limit whose flag is not given keeps its [`DuckDbLimits::default`].
    pub fn duckdb_limits(&self) -> Option<DuckDbLimits> {
        if self.duckdb_memory_limit.is_none() && self.duckdb_threads.is_none() {
            return None;
        }
        let defaults = DuckDbLimits::default();
        Some(DuckDbLimits {
            memory_limit_bytes: self
                .duckdb_memory_limit
                .unwrap_or(defaults.memory_limit_bytes),
            threads: self.duckdb_threads.unwrap_or(defaults.threads),
        })
    }

    /// The first `--duckdb-*` flag given, or `None` when there is none.
    pub fn duckdb_flag(&self) -> Option<&'static str> {
        if self.duckdb_memory_limit.is_some() {
            Some(DUCKDB_MEMORY_LIMIT_FLAG)
        } else if self.duckdb_threads.is_some() {
            Some(DUCKDB_THREADS_FLAG)
        } else {
            None
        }
    }
}

/// The default of `--row-budget`, [`DEFAULT_ROW_BUDGET`] rows.
const DEFAULT_ROW_BUDGET_ROWS: NonZeroU64 = match NonZeroU64::new(DEFAULT_ROW_BUDGET) {
    Some(rows) => rows,
    None => NonZeroU64::MIN,
};

/// The row budget of the commands that profile: `profile`, `discover`,
/// `model`, `resolve`, `metric` and `eval engine`.
///
/// It is listed under the same heading as the [`Limits`], after them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Args)]
#[command(next_help_heading = "Limits")]
pub struct RowBudget {
    /// The most rows profiling reads from one table, a whole number of rows of
    /// at least 1.
    ///
    /// One bounded count of at most ROWS + 1 rows decides for each table.
    /// A table of at most ROWS rows is read whole, and every statistic is
    /// exact.
    /// A larger table is profiled on a sample of at most ROWS rows, which
    /// relationship discovery reads too: its rowCount is estimated, its column
    /// statistics are sampled and describe the sample, and sampleSize is the
    /// number of rows of the sample.
    #[arg(
        long,
        value_name = "ROWS",
        value_parser = positive::<NonZeroU64>,
        default_value_t = DEFAULT_ROW_BUDGET_ROWS
    )]
    pub row_budget: NonZeroU64,
}

impl RowBudget {
    /// The options profiling runs with: [`ProfileOptions::default`] unless
    /// `--row-budget` is given.
    pub fn profile_options(&self) -> ProfileOptions {
        ProfileOptions {
            row_budget: self.row_budget.get(),
        }
    }
}

/// Parses a whole number of at least 1.
fn positive<T: FromStr<Err = ParseIntError>>(value: &str) -> Result<T, String> {
    value.parse().map_err(|error: ParseIntError| {
        match error.kind() {
            IntErrorKind::Zero => "must be at least 1",
            IntErrorKind::PosOverflow => "is too large",
            _ => "expected a whole number of at least 1",
        }
        .to_string()
    })
}

/// The units of a memory size, in lowercase, and the bytes of each.
const MEMORY_UNITS: [(&str, u64); 7] = [
    ("b", 1),
    ("kb", 1000),
    ("mb", 1000 * 1000),
    ("gb", 1000 * 1000 * 1000),
    ("kib", 1 << 10),
    ("mib", 1 << 20),
    ("gib", 1 << 30),
];

/// The message of a memory size that is not a whole number and a unit.
const MEMORY_SIZE_FORMAT: &str =
    "expected a whole number followed by B, KB, MB, GB, KiB, MiB or GiB, such as 512MiB";

/// Parses a memory size, a whole number followed by a unit, into bytes.
///
/// The unit is B, KB, MB, GB, KiB, MiB or GiB in any case; spaces may surround
/// it.
/// KB, MB and GB count by 1000 and KiB, MiB and GiB by 1024, as DuckDB reads
/// them.
/// A size of zero bytes, or of more bytes than a `u64` holds, is refused.
fn memory_size(value: &str) -> Result<NonZeroU64, String> {
    let value = value.trim();
    let digits = value
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(digits);
    if number.is_empty() {
        return Err(MEMORY_SIZE_FORMAT.to_string());
    }
    let unit = unit.trim().to_ascii_lowercase();
    let Some((_, bytes_per_unit)) = MEMORY_UNITS.iter().find(|(name, _)| *name == unit) else {
        return Err(MEMORY_SIZE_FORMAT.to_string());
    };
    let bytes = number
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(*bytes_per_unit))
        .ok_or_else(|| "is too large".to_string())?;
    NonZeroU64::new(bytes).ok_or_else(|| "must be more than zero bytes".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Probe {
        #[command(flatten)]
        limits: Limits,
    }

    fn parse(args: &[&str]) -> Result<Limits, clap::Error> {
        Probe::try_parse_from(std::iter::once("probe").chain(args.iter().copied()))
            .map(|probe| probe.limits)
    }

    #[derive(Debug, Parser)]
    struct BudgetProbe {
        #[command(flatten)]
        budget: RowBudget,
    }

    fn parse_budget(args: &[&str]) -> Result<RowBudget, clap::Error> {
        BudgetProbe::try_parse_from(std::iter::once("probe").chain(args.iter().copied()))
            .map(|probe| probe.budget)
    }

    #[test]
    fn the_row_budget_defaults_to_the_core_default_and_takes_a_positive_count() {
        assert_eq!(DEFAULT_ROW_BUDGET_ROWS.get(), DEFAULT_ROW_BUDGET);
        let budget = parse_budget(&[]).unwrap();
        assert_eq!(budget.profile_options(), ProfileOptions::default());
        let budget = parse_budget(&["--row-budget", "25"]).unwrap();
        assert_eq!(budget.profile_options(), ProfileOptions { row_budget: 25 });

        for value in ["0", "-1", "many", "1.5", "99999999999999999999"] {
            let error = parse_budget(&[&format!("--row-budget={value}")]).expect_err(value);
            assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
            assert_eq!(error.exit_code(), 2);
            let message = error.to_string();
            assert!(message.contains("--row-budget"), "{value}: {message}");
        }
    }

    fn size(value: &str) -> u64 {
        match memory_size(value) {
            Ok(bytes) => bytes.get(),
            Err(message) => panic!("{value:?} was refused: {message}"),
        }
    }

    #[test]
    fn memory_sizes_count_decimal_and_binary_units_in_any_case() {
        for (value, bytes) in [
            ("1B", 1),
            ("7b", 7),
            ("1KB", 1000),
            ("1kb", 1000),
            ("512MB", 512_000_000),
            ("2GB", 2_000_000_000),
            ("1KiB", 1024),
            ("1kib", 1024),
            ("512MiB", 512 << 20),
            ("512mib", 512 << 20),
            ("512MIB", 512 << 20),
            ("4GiB", 4 << 30),
            ("3gib", 3 << 30),
            ("512 MiB", 512 << 20),
            (" 64KB ", 64_000),
            ("18446744073709551615B", u64::MAX),
        ] {
            assert_eq!(size(value), bytes, "{value}");
        }
    }

    #[test]
    fn malformed_zero_and_overflowing_memory_sizes_are_refused() {
        for value in [
            "", "lots", "512", "MiB", "-1MiB", "+1MiB", "1.5GiB", "1TB", "1TiB", "1 M", "1MiBs",
            "1e3MB", "0x10MB",
        ] {
            let message = memory_size(value).expect_err(value);
            assert_eq!(message, MEMORY_SIZE_FORMAT, "{value}");
        }
        for value in ["0B", "0MiB", "0GB", "000KB"] {
            assert_eq!(
                memory_size(value).expect_err(value),
                "must be more than zero bytes",
                "{value}"
            );
        }
        for value in [
            "18446744073709551616B",
            "17179869184GiB",
            "18446744073709552KB",
            "99999999999999999999999MB",
        ] {
            assert_eq!(
                memory_size(value).expect_err(value),
                "is too large",
                "{value}"
            );
        }
    }

    #[test]
    fn counts_must_be_whole_numbers_of_at_least_one() {
        assert_eq!(
            positive::<NonZeroUsize>("3"),
            Ok(NonZeroUsize::new(3).unwrap())
        );
        assert_eq!(
            positive::<NonZeroU64>("200"),
            Ok(NonZeroU64::new(200).unwrap())
        );
        assert_eq!(
            positive::<NonZeroUsize>("0").unwrap_err(),
            "must be at least 1"
        );
        assert_eq!(
            positive::<NonZeroU64>("99999999999999999999").unwrap_err(),
            "is too large"
        );
        for value in ["", "abc", "-1", "1.5", "1e3", "2 "] {
            assert_eq!(
                positive::<NonZeroUsize>(value).unwrap_err(),
                "expected a whole number of at least 1",
                "{value:?}"
            );
        }
    }

    #[test]
    fn no_flag_gives_the_default_options_and_no_duckdb_limits() {
        let limits = parse(&[]).unwrap();
        assert_eq!(limits.query_options(), QueryOptions::default());
        assert_eq!(limits.duckdb_limits(), None);
        assert_eq!(limits.duckdb_flag(), None);
    }

    #[test]
    fn flags_build_the_query_options() {
        let limits = parse(&[
            "--max-batch-rows",
            "2",
            "--max-rows",
            "5",
            "--statement-timeout-ms",
            "200",
        ])
        .unwrap();
        let options = limits.query_options();
        assert_eq!(options.max_batch_rows.get(), 2);
        assert_eq!(options.max_rows, NonZeroUsize::new(5));
        assert_eq!(options.statement_timeout, Some(Duration::from_millis(200)));
        assert_eq!(limits.duckdb_limits(), None);
    }

    #[test]
    fn duckdb_flags_build_the_limits_and_keep_the_other_default() {
        let limits = parse(&["--duckdb-threads", "2"]).unwrap();
        assert_eq!(
            limits.duckdb_limits(),
            Some(DuckDbLimits {
                memory_limit_bytes: DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES,
                threads: NonZeroUsize::new(2).unwrap(),
            })
        );
        assert_eq!(limits.duckdb_flag(), Some("--duckdb-threads"));
        assert_eq!(limits.query_options(), QueryOptions::default());

        let limits = parse(&["--duckdb-memory-limit", "512MiB"]).unwrap();
        assert_eq!(
            limits.duckdb_limits(),
            Some(DuckDbLimits {
                memory_limit_bytes: NonZeroU64::new(512 << 20).unwrap(),
                threads: DuckDbLimits::DEFAULT_THREADS,
            })
        );
        assert_eq!(limits.duckdb_flag(), Some("--duckdb-memory-limit"));

        let limits = parse(&["--duckdb-threads", "3", "--duckdb-memory-limit", "1GB"]).unwrap();
        assert_eq!(
            limits.duckdb_limits(),
            Some(DuckDbLimits {
                memory_limit_bytes: NonZeroU64::new(1_000_000_000).unwrap(),
                threads: NonZeroUsize::new(3).unwrap(),
            })
        );
        assert!(limits.duckdb_flag().is_some());
    }

    #[test]
    fn the_documented_defaults_are_the_core_defaults() {
        // The help of the DuckDB flags states 4GiB and 4 threads.
        assert_eq!(DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES.get(), 4 << 30);
        assert_eq!(DuckDbLimits::DEFAULT_THREADS.get(), 4);
        assert_eq!(QueryOptions::DEFAULT_MAX_BATCH_ROWS.get(), 8192);
    }

    #[test]
    fn invalid_values_are_usage_errors() {
        for (args, flag) in [
            (["--max-rows", "0"], "--max-rows"),
            (["--max-rows", "many"], "--max-rows"),
            (["--max-batch-rows", "0"], "--max-batch-rows"),
            (["--duckdb-threads", "0"], "--duckdb-threads"),
            (["--duckdb-threads", "two"], "--duckdb-threads"),
            (["--statement-timeout-ms", "abc"], "--statement-timeout-ms"),
            (["--statement-timeout-ms", "0"], "--statement-timeout-ms"),
            (["--duckdb-memory-limit", "lots"], "--duckdb-memory-limit"),
            (["--duckdb-memory-limit", "0MB"], "--duckdb-memory-limit"),
        ] {
            let error = parse(&args).expect_err(flag);
            assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
            assert_eq!(error.exit_code(), 2);
            let message = error.to_string();
            assert!(message.contains(flag), "{args:?}: {message}");
            assert!(message.contains(args[1]), "{args:?}: {message}");
        }
    }
}
