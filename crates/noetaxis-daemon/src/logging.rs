//! The structured log of `noetaxisd run`, with redaction.
//!
//! [`install`] makes the daemon's `tracing` events at its [`LogLevel`] and
//! above into log records on stderr, one JSON object per line:
//!
//! ```json
//! {"timestamp":"2026-12-17T02:20:59.123456Z","level":"info","target":"noetaxisd","message":"secret backend selected","fields":{"backend":"file"}}
//! ```
//!
//! - `timestamp`: when the record was written, RFC 3339 in UTC.
//! - `level`: one of `error`, `warn`, `info`, `debug`, `trace`.
//! - `target`: the module that wrote the record.
//! - `message`: the record's text, or the empty string when it has none.
//! - `fields`: the record's other fields by name, each a string, number or
//!   boolean.
//!
//! Every line passes through a [`Redactor`] before it is written: each
//! secret value registered with it, such as the local token or a resolved
//! source password, and the userinfo of any URL in the line are replaced by
//! [`REDACTED`].
//! The redaction is a last line of defense: no code logs a secret on purpose.
//!
//! Only `run` installs the log; the one-shot commands of `noetaxisd` write
//! nothing but their answer or their single `error:` line.
//! At the default level, [`LogLevel::Warn`], a run that hits no warning
//! writes nothing to stderr.
//! The `log` crate's records are not bridged, so a dependency that logs
//! through `log` writes nothing.

use std::fmt;
use std::io::{self, Write};
use std::str::FromStr;
use std::sync::{Arc, PoisonError, RwLock};

pub use noetaxis_core::config::REDACTED;
use serde::Serialize;
use serde_json::{Map, Number, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};
use tracing_subscriber::registry::LookupSpan;

/// The environment variable that sets the log level of `noetaxisd run`
/// when its `--log-level` flag is not given.
pub const LOG_LEVEL_VAR: &str = "NOETAXIS_LOG_LEVEL";

/// The verbosity of the log: a level writes its own records and those of
/// every level before it in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    /// Failures only.
    Error,
    /// Failures and warnings; the default.
    Warn,
    /// Also what the daemon does, such as the secret backend it selected.
    Info,
    /// Also details useful when debugging.
    Debug,
    /// Everything; the most verbose level.
    Trace,
}

impl LogLevel {
    /// The level of a run that sets none.
    pub const DEFAULT: Self = Self::Warn;

    /// Every level, from the least to the most verbose.
    pub const ALL: [Self; 5] = [
        Self::Error,
        Self::Warn,
        Self::Info,
        Self::Debug,
        Self::Trace,
    ];

    /// The level's name, as the flag, the environment variable and a log
    /// record's `level` spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    fn filter(self) -> LevelFilter {
        match self {
            Self::Error => LevelFilter::ERROR,
            Self::Warn => LevelFilter::WARN,
            Self::Info => LevelFilter::INFO,
            Self::Debug => LevelFilter::DEBUG,
            Self::Trace => LevelFilter::TRACE,
        }
    }

    fn of(level: Level) -> Self {
        if level == Level::ERROR {
            Self::Error
        } else if level == Level::WARN {
            Self::Warn
        } else if level == Level::INFO {
            Self::Info
        } else if level == Level::DEBUG {
            Self::Debug
        } else {
            Self::Trace
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A log level name that is none of [`LogLevel::ALL`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown log level {0:?}; expected one of error, warn, info, debug, trace")]
pub struct UnknownLogLevel(String);

impl FromStr for LogLevel {
    type Err = UnknownLogLevel;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|level| level.as_str() == name)
            .ok_or_else(|| UnknownLogLevel(name.to_owned()))
    }
}

/// The log could not be installed, because a global `tracing` subscriber
/// was already set.
#[derive(Debug, thiserror::Error)]
#[error("cannot install the log: {0}")]
pub struct InstallError(String);

/// Installs the log as the process's global `tracing` subscriber: records
/// at `level` and above, as JSON lines on stderr, redacted by `redactor`.
pub fn install(level: LogLevel, redactor: Redactor) -> Result<(), InstallError> {
    tracing_subscriber::fmt()
        .with_max_level(level.filter())
        .event_format(JsonLines)
        .with_writer(Redacting::new(redactor, io::stderr))
        .try_init()
        .map_err(|error| InstallError(error.to_string()))
}

/// The secret values the log must never show.
///
/// Clones share their values, so a value registered through one clone is
/// redacted by all of them.
/// [`Redactor::register`] adds a value with its percent-encoded forms, in
/// upper and lower case hexadecimal, and the form it takes inside a JSON
/// string; [`Redactor::redact`] replaces each of them, and the userinfo of
/// every URL, by [`REDACTED`].
#[derive(Clone, Default)]
pub struct Redactor {
    forms: Arc<RwLock<Vec<String>>>,
}

impl Redactor {
    /// A redactor with no value yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `value`, so that it and its encoded forms are redacted
    /// from now on; an empty value is ignored.
    pub fn register(&self, value: &str) {
        if value.is_empty() {
            return;
        }
        let candidates = [
            value.to_owned(),
            percent_encoded(value, b"0123456789ABCDEF"),
            percent_encoded(value, b"0123456789abcdef"),
            json_escaped(value),
        ];
        let mut forms = self.forms.write().unwrap_or_else(PoisonError::into_inner);
        for form in candidates {
            if !form.is_empty() && !forms.contains(&form) {
                forms.push(form);
            }
        }
        // The longest form first, so a value that holds a shorter one is
        // replaced whole.
        forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
    }

    /// `text` with every registered form and the userinfo of every URL
    /// replaced by [`REDACTED`].
    pub fn redact(&self, text: &str) -> String {
        let mut text = text.to_owned();
        {
            let forms = self.forms.read().unwrap_or_else(PoisonError::into_inner);
            for form in forms.iter() {
                if text.contains(form.as_str()) {
                    text = text.replace(form.as_str(), REDACTED);
                }
            }
        }
        redact_userinfo(&text)
    }
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let forms = self
            .forms
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("Redactor").field("forms", &forms).finish()
    }
}

/// `value` with every byte other than an ASCII letter, digit, `-`, `.`, `_`
/// or `~` written as `%` and two digits of `hex`.
fn percent_encoded(value: &str, hex: &[u8; 16]) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(hex[usize::from(byte >> 4)]));
            encoded.push(char::from(hex[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// `value` as it appears between the quotes of a JSON string.
fn json_escaped(value: &str) -> String {
    serde_json::to_string(value)
        .ok()
        .and_then(|quoted| {
            quoted
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

/// `text` with the userinfo of every URL, what lies between `://` and the
/// last `@` of the authority, replaced by [`REDACTED`].
fn redact_userinfo(text: &str) -> String {
    let mut redacted = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let (head, tail) = rest.split_at(scheme_end + "://".len());
        redacted.push_str(head);
        let authority_end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '\\' | '<' | '>')
            })
            .unwrap_or(tail.len());
        match tail[..authority_end].rfind('@') {
            Some(userinfo_end) => {
                redacted.push_str(REDACTED);
                rest = &tail[userinfo_end..];
            }
            None => rest = tail,
        }
    }
    redacted.push_str(rest);
    redacted
}

/// A log record as one line of JSON.
#[derive(Serialize)]
struct Record<'a> {
    timestamp: String,
    level: &'static str,
    target: &'a str,
    message: String,
    fields: Map<String, Value>,
}

/// The event format of the log: one [`Record`] per line.
struct JsonLines;

impl<S, N> FormatEvent<S, N> for JsonLines
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut timestamp = String::new();
        SystemTime.format_time(&mut Writer::new(&mut timestamp))?;
        let mut fields = Fields::default();
        event.record(&mut fields);
        let metadata = event.metadata();
        let record = Record {
            timestamp,
            level: LogLevel::of(*metadata.level()).as_str(),
            target: metadata.target(),
            message: fields.message,
            fields: fields.others,
        };
        let line = serde_json::to_string(&record).map_err(|_| fmt::Error)?;
        writeln!(writer, "{line}")
    }
}

/// The fields of one event: its message and the others by name.
#[derive(Default)]
struct Fields {
    message: String,
    others: Map<String, Value>,
}

impl Fields {
    fn insert(&mut self, field: &Field, value: Value) {
        if field.name() == "message" {
            self.message = match value {
                Value::String(text) => text,
                other => other.to_string(),
            };
        } else {
            self.others.insert(field.name().to_owned(), value);
        }
    }
}

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        let value =
            Number::from_f64(value).map_or_else(|| Value::String(value.to_string()), Value::Number);
        self.insert(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, Value::Bool(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, Value::String(value.to_owned()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.insert(field, Value::String(format!("{value:?}")));
    }
}

/// Makes writers that redact what they are given before passing it on to
/// the writer `inner` makes.
struct Redacting<M> {
    redactor: Redactor,
    inner: M,
}

impl<M> Redacting<M> {
    fn new(redactor: Redactor, inner: M) -> Self {
        Self { redactor, inner }
    }
}

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for Redacting<M> {
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter {
            redactor: self.redactor.clone(),
            inner: self.inner.make_writer(),
            pending: Vec::new(),
        }
    }
}

/// The writer of one record: it collects the record's text and writes it
/// redacted, in one write, when it is flushed or dropped.
///
/// The `fmt` subscriber formats a whole record before it writes it, so a
/// secret never straddles two writers.
struct RedactingWriter<W: Write> {
    redactor: Redactor,
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> RedactingWriter<W> {
    fn emit(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending);
        let redacted = self.redactor.redact(&String::from_utf8_lossy(&pending));
        self.inner
            .write_all(redacted.as_bytes())
            .and_then(|()| self.inner.flush())
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.emit()
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        // There is nowhere left to report a failure to write to stderr.
        let _ = self.emit();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn a_registered_value_is_redacted_plain() {
        let redactor = Redactor::new();
        redactor.register("hunter2");
        assert_eq!(
            redactor.redact("password=hunter2 and again hunter2"),
            "password=[REDACTED] and again [REDACTED]"
        );
        assert_eq!(redactor.redact("nothing here"), "nothing here");
    }

    #[test]
    fn a_registered_value_is_redacted_percent_encoded_in_either_case() {
        let redactor = Redactor::new();
        redactor.register("p@ss w/rd:é");
        let upper = "p%40ss%20w%2Frd%3A%C3%A9";
        let lower = "p%40ss%20w%2frd%3a%c3%a9";
        assert_eq!(redactor.redact(&format!("a={upper}")), "a=[REDACTED]");
        assert_eq!(redactor.redact(&format!("a={lower}")), "a=[REDACTED]");
        assert_eq!(redactor.redact("a=p@ss w/rd:é"), "a=[REDACTED]");
    }

    #[test]
    fn a_registered_value_is_redacted_inside_a_json_string() {
        let redactor = Redactor::new();
        redactor.register("quote\"back\\slash");
        let line =
            serde_json::to_string(&serde_json::json!({ "f": "quote\"back\\slash" })).unwrap();
        assert_eq!(redactor.redact(&line), r#"{"f":"[REDACTED]"}"#);
    }

    #[test]
    fn the_userinfo_of_every_url_is_redacted() {
        let redactor = Redactor::new();
        assert_eq!(
            redactor
                .redact("connect postgres://reader:s3cret@db.example:5432/app?sslmode=require now"),
            "connect postgres://[REDACTED]@db.example:5432/app?sslmode=require now"
        );
        assert_eq!(
            redactor
                .redact(r#"{"url":"postgresql://only-user@host/db","b":"https://x.example/a@b"}"#),
            r#"{"url":"postgresql://[REDACTED]@host/db","b":"https://x.example/a@b"}"#
        );
        assert_eq!(
            redactor.redact("two a://u:p@h and b://v:q@k/x"),
            "two a://[REDACTED]@h and b://[REDACTED]@k/x"
        );
        assert_eq!(redactor.redact("no url :// here"), "no url :// here");
    }

    #[test]
    fn a_token_registered_through_one_clone_is_redacted_by_all() {
        let redactor = Redactor::new();
        let clone = redactor.clone();
        let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        clone.register(token);
        assert_eq!(
            redactor.redact(&format!("Authorization: Bearer {token}")),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(format!("{redactor:?}"), "Redactor { forms: 1 }");
    }

    #[test]
    fn an_empty_value_is_ignored() {
        let redactor = Redactor::new();
        redactor.register("");
        assert_eq!(redactor.redact("text"), "text");
    }

    #[test]
    fn levels_parse_by_name_only() {
        for level in LogLevel::ALL {
            assert_eq!(level.as_str().parse::<LogLevel>(), Ok(level));
            assert_eq!(level.to_string(), level.as_str());
        }
        assert!(LogLevel::Error < LogLevel::Trace);
        assert_eq!(LogLevel::DEFAULT, LogLevel::Warn);
        let error = "WARN".parse::<LogLevel>().unwrap_err();
        assert_eq!(
            error.to_string(),
            "unknown log level \"WARN\"; expected one of error, warn, info, debug, trace"
        );
    }

    /// Collects what the log writes.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn captured_log(level: LogLevel, redactor: Redactor, emit: impl FnOnce()) -> String {
        let captured = Captured::default();
        let sink = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(level.filter())
            .event_format(JsonLines)
            .with_writer(Redacting::new(redactor, move || sink.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, emit);
        String::from_utf8(captured.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn records_are_redacted_json_lines_at_their_level_and_above() {
        let redactor = Redactor::new();
        redactor.register("t0ken");
        let log = captured_log(LogLevel::Info, redactor, || {
            tracing::info!(backend = "file", count = 3_u64, ok = true, "selected t0ken");
            tracing::warn!(url = "postgres://u:pw@h/db", "a warning");
            tracing::debug!("not at info");
        });
        let lines: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{log}");
        let first = lines[0].as_object().unwrap();
        let mut keys: Vec<&str> = first.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["fields", "level", "message", "target", "timestamp"]);
        assert_eq!(first["level"], "info");
        assert_eq!(first["target"], module_path!());
        assert_eq!(first["message"], "selected [REDACTED]");
        assert_eq!(
            first["fields"],
            serde_json::json!({ "backend": "file", "count": 3, "ok": true })
        );
        assert!(first["timestamp"].as_str().unwrap().ends_with('Z'));
        assert_eq!(lines[1]["level"], "warn");
        assert_eq!(lines[1]["fields"]["url"], "postgres://[REDACTED]@h/db");
        assert!(!log.contains("t0ken"));
    }

    #[test]
    fn the_default_level_writes_no_info_record() {
        let log = captured_log(LogLevel::DEFAULT, Redactor::new(), || {
            tracing::info!("quiet");
            tracing::debug!("quieter");
        });
        assert_eq!(log, "");
    }
}
