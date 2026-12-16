//! Parsing of `postgres://` and `postgresql://` URLs.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.
//! Nothing here formats a password or a whole URL into an error: a
//! [`Error::Config`] names the field at fault and says what is wrong with it.

use std::fmt;

use crate::config::Secret;
use crate::error::{Error, Result};

/// The default PostgreSQL port.
const DEFAULT_PORT: u16 = 5432;

/// The URL schemes a location may start with, compared ASCII case-insensitively.
const SCHEMES: [&str; 2] = ["postgresql://", "postgres://"];

/// The query parameters a URL may carry.
const PARAMETERS: [&str; 4] = ["user", "password", "sslmode", "sslrootcert"];

/// The environment variable a password is read from when the URL has none.
pub(super) const PASSWORD_VARIABLE: &str = "PGPASSWORD";

/// How a connection uses TLS; see the module documentation of
/// [`postgres`](super) for each mode's meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SslMode {
    /// No TLS.
    Disable,
    /// TLS without verifying the server certificate.
    Require,
    /// TLS with the certificate chain and the host name verified.
    VerifyFull,
}

impl SslMode {
    /// The `sslmode` value naming this mode.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Require => "require",
            Self::VerifyFull => "verify-full",
        }
    }

    /// The mode a `sslmode` value names, or `Error::Config` for any value
    /// this connector does not implement.
    ///
    /// The refusal never echoes the value, which may be a mistyped secret.
    fn parse(value: &str) -> Result<Self> {
        match value {
            "disable" => Ok(Self::Disable),
            "require" => Ok(Self::Require),
            "verify-full" => Ok(Self::VerifyFull),
            _ => Err(Error::config(
                "sslmode",
                "the value is not one of disable, require or verify-full, the modes this \
                 connector implements; prefer, allow and verify-ca are not supported",
            )),
        }
    }
}

/// Everything a URL says about where and how to connect, except the password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Settings {
    /// The scheme as written without `://`, lower-cased: `postgres` or `postgresql`.
    pub(super) scheme: &'static str,
    /// The user name, or `None` for the operating-system user name.
    pub(super) user: Option<String>,
    /// The host name or IP address, without brackets for IPv6.
    pub(super) host: String,
    /// The TCP port.
    pub(super) port: u16,
    /// The database name, or `None` for the server's default (the user name).
    pub(super) dbname: Option<String>,
    /// The TLS mode.
    pub(super) ssl_mode: SslMode,
    /// The path of a PEM file of trusted certificate authorities.
    pub(super) ssl_root_cert: Option<String>,
}

impl Settings {
    /// The connection target as `host:port/database`, used in errors.
    ///
    /// It holds no user name and no password.
    pub(super) fn target(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match &self.dbname {
            Some(dbname) => format!("{host}:{}/{dbname}", self.port),
            None => format!("{host}:{}", self.port),
        }
    }

    /// The URL of these settings, which never holds a password.
    ///
    /// Parsing it gives back the same settings.
    pub(super) fn location(&self) -> String {
        let mut url = format!("{}://", self.scheme);
        if let Some(user) = &self.user {
            url.push_str(&encode(user, ""));
            url.push('@');
        }
        if self.host.contains(':') {
            url.push('[');
            url.push_str(&self.host);
            url.push(']');
        } else {
            url.push_str(&encode(&self.host, ""));
        }
        url.push_str(&format!(":{}", self.port));
        if let Some(dbname) = &self.dbname {
            url.push('/');
            url.push_str(&encode(dbname, ""));
        }
        url.push_str("?sslmode=");
        url.push_str(self.ssl_mode.as_str());
        if let Some(path) = &self.ssl_root_cert {
            url.push_str("&sslrootcert=");
            url.push_str(&encode(path, "/"));
        }
        url
    }
}

/// A parsed URL: its settings and the password it carries, if any.
pub(super) struct ParsedUrl {
    pub(super) settings: Settings,
    pub(super) password: Option<Secret>,
}

impl fmt::Debug for ParsedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedUrl")
            .field("settings", &self.settings)
            .field("password", &self.password)
            .finish()
    }
}

/// Parses a `postgres://` or `postgresql://` URL.
///
/// The grammar is `scheme://[user[:password]@]host[:port][/dbname][?key=value&...]`,
/// with percent-encoding allowed in every component; the module documentation of
/// [`postgres`](super) lists the parameters.
pub(super) fn parse(url: &str) -> Result<ParsedUrl> {
    let (scheme, rest) = SCHEMES
        .iter()
        .copied()
        .find_map(|scheme| {
            let prefix = url.get(..scheme.len())?;
            prefix
                .eq_ignore_ascii_case(scheme)
                .then(|| (scheme.trim_end_matches("://"), url.get(scheme.len()..)))
        })
        .and_then(|(scheme, rest)| Some((scheme, rest?)))
        .ok_or_else(|| {
            Error::config(
                "location",
                "a PostgreSQL location must be a URL starting with postgres:// or postgresql://",
            )
        })?;

    // As in libpq, the userinfo ends at the first `@` that comes before any `/`.
    let (userinfo, rest) = match rest.find(['@', '/']) {
        Some(at) if rest[at..].starts_with('@') => (Some(&rest[..at]), &rest[at + 1..]),
        _ => (None, rest),
    };
    if rest.contains('#') {
        return Err(Error::config(
            "location",
            "a URL fragment (`#`) is not supported; percent-encode a `#` in a value as %23",
        ));
    }
    let (rest, query) = match rest.split_once('?') {
        Some((rest, query)) => (rest, Some(query)),
        None => (rest, None),
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, Some(path)),
        None => (rest, None),
    };

    let (mut user, mut password) = match userinfo {
        Some(userinfo) => match userinfo.split_once(':') {
            Some((user, password)) => (
                non_empty(decode(user, "user")?),
                Some(decode(password, "password")?),
            ),
            None => (non_empty(decode(userinfo, "user")?), None),
        },
        None => (None, None),
    };
    let (host, port) = host_and_port(authority)?;
    let dbname = match path {
        Some(path) => non_empty(decode(path, "dbname")?),
        None => None,
    };

    let mut ssl_mode = None;
    let mut ssl_root_cert = None;
    for pair in query.into_iter().flat_map(|query| query.split('&')) {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key, "location")?;
        let field = PARAMETERS
            .iter()
            .copied()
            .find(|parameter| *parameter == key)
            .ok_or_else(|| unknown_parameter(&key))?;
        let value = decode(value, field)?;
        let slot = match field {
            "user" => &mut user,
            "password" => &mut password,
            "sslmode" => &mut ssl_mode,
            _ => &mut ssl_root_cert,
        };
        if slot.is_some() {
            return Err(Error::config(
                field,
                "the value is given more than once in the URL",
            ));
        }
        *slot = Some(value);
    }

    let ssl_mode = match ssl_mode {
        Some(value) => SslMode::parse(&value)?,
        None => SslMode::VerifyFull,
    };
    let ssl_root_cert = ssl_root_cert.filter(|path| !path.is_empty());
    if ssl_root_cert.is_some() && ssl_mode != SslMode::VerifyFull {
        return Err(Error::config(
            "sslrootcert",
            "a root certificate is used only with sslmode=verify-full; libpq would verify \
             the certificate authority with it, which this connector does not implement \
             for other modes",
        ));
    }

    Ok(ParsedUrl {
        settings: Settings {
            scheme,
            user: user.and_then(non_empty),
            host,
            port,
            dbname,
            ssl_mode,
            ssl_root_cert,
        },
        password: password.filter(|value| !value.is_empty()).map(Secret::new),
    })
}

/// The password from `lookup` of [`PASSWORD_VARIABLE`], if it is set and not
/// empty.
pub(super) fn password_from_environment(lookup: impl Fn(&str) -> Option<String>) -> Option<Secret> {
    lookup(PASSWORD_VARIABLE)
        .filter(|value| !value.is_empty())
        .map(Secret::new)
}

/// The refusal of a query parameter this connector does not know.
///
/// It names the parameter when its name is a plain word, and never echoes the
/// value.
fn unknown_parameter(key: &str) -> Error {
    let plain = !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    let message = format!(
        "{} is not supported; the parameters this connector reads are {}",
        if plain {
            format!("the URL parameter `{key}`")
        } else {
            "a URL parameter".to_string()
        },
        PARAMETERS.join(", ")
    );
    Error::config(if plain { key } else { "location" }, message)
}

/// The host and port of the authority part of a URL.
fn host_and_port(authority: &str) -> Result<(String, u16)> {
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']').ok_or_else(|| {
            Error::config("host", "an IPv6 address in brackets is missing its `]`")
        })?;
        let port = match after {
            "" => None,
            after => Some(after.strip_prefix(':').ok_or_else(|| {
                Error::config("host", "only a `:port` may follow a bracketed IPv6 address")
            })?),
        };
        (host.to_string(), port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        (decode(host, "host")?, port)
    };
    if host.is_empty() || host.starts_with('/') {
        return Err(Error::config(
            "host",
            "a host name or IP address is required; Unix-domain sockets are not supported",
        ));
    }
    if host.contains(',') {
        return Err(Error::config(
            "host",
            "a URL with several hosts is not supported",
        ));
    }
    let port = match port {
        None | Some("") => DEFAULT_PORT,
        Some(port) => port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| Error::config("port", "the port must be a number from 1 to 65535"))?,
    };
    Ok((host, port))
}

/// `value`, or `None` when it is empty.
fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

/// Decodes the percent-encoding of one URL component.
///
/// A `+` stays a `+`, as in libpq.
/// A malformed escape or bytes that are not UTF-8 are `Error::Config` on
/// `field`, without the component's text.
fn decode(component: &str, field: &str) -> Result<String> {
    let bytes = component.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let digits = bytes
                .get(index + 1..index + 3)
                .and_then(|digits| std::str::from_utf8(digits).ok())
                .and_then(|digits| u8::from_str_radix(digits, 16).ok())
                .ok_or_else(|| {
                    Error::config(
                        field,
                        "the URL holds a `%` that is not followed by two hexadecimal digits",
                    )
                })?;
            decoded.push(digits);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    String::from_utf8(decoded)
        .map_err(|_| Error::config(field, "the percent-decoded value is not valid UTF-8"))
}

/// Percent-encodes `value`, keeping unreserved characters and those in `keep`.
fn encode(value: &str, keep: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        let character = char::from(byte);
        if byte.is_ascii_alphanumeric() || "-._~".contains(character) || keep.contains(character) {
            encoded.push(character);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "s3cret@pw/42%";
    const ENCODED_SECRET: &str = "s3cret%40pw%2F42%25";

    fn parsed(url: &str) -> ParsedUrl {
        match parse(url) {
            Ok(parsed) => parsed,
            Err(error) => panic!("{url} was refused: {error}"),
        }
    }

    fn refused(url: &str) -> (String, String) {
        match parse(url) {
            Err(Error::Config { field, message }) => (field, message),
            other => panic!("{url} was not refused with Error::Config: {other:?}"),
        }
    }

    fn assert_no_secret(text: &str) {
        for leak in [SECRET, ENCODED_SECRET, "s3cret"] {
            assert!(!text.contains(leak), "{text}");
        }
    }

    #[test]
    fn every_component_is_read_and_percent_decoded() {
        let url = format!(
            "postgres://us%40er:{ENCODED_SECRET}@db.example.com:6543/my%20db?sslmode=require"
        );
        let parsed = parsed(&url);
        assert_eq!(
            parsed.settings,
            Settings {
                scheme: "postgres",
                user: Some("us@er".into()),
                host: "db.example.com".into(),
                port: 6543,
                dbname: Some("my db".into()),
                ssl_mode: SslMode::Require,
                ssl_root_cert: None,
            }
        );
        assert_eq!(parsed.password.as_ref().map(Secret::expose), Some(SECRET));
        assert_eq!(parsed.settings.target(), "db.example.com:6543/my db");
    }

    #[test]
    fn both_schemes_any_case_and_defaults() {
        for url in [
            "postgresql://host",
            "POSTGRESQL://host/",
            "Postgres://host:/",
        ] {
            let settings = parsed(url).settings;
            assert_eq!(settings.host, "host", "{url}");
            assert_eq!(settings.port, 5432, "{url}");
            assert_eq!(settings.user, None, "{url}");
            assert_eq!(settings.dbname, None, "{url}");
            assert_eq!(settings.ssl_mode, SslMode::VerifyFull, "{url}");
        }
        assert_eq!(parsed("postgresql://h").settings.scheme, "postgresql");
        assert_eq!(parsed("POSTGRES://h").settings.scheme, "postgres");
        assert_eq!(parsed("postgres://h").settings.target(), "h:5432");
    }

    #[test]
    fn a_bracketed_ipv6_host_keeps_its_port() {
        let settings = parsed("postgres://u@[::1]:5433/db").settings;
        assert_eq!(settings.host, "::1");
        assert_eq!(settings.port, 5433);
        assert_eq!(settings.target(), "[::1]:5433/db");
        assert_eq!(
            settings.location(),
            "postgres://u@[::1]:5433/db?sslmode=verify-full"
        );
    }

    #[test]
    fn user_and_password_parameters_are_read() {
        let url = format!("postgres://host/db?user=reader&password={ENCODED_SECRET}");
        let parsed = parsed(&url);
        assert_eq!(parsed.settings.user.as_deref(), Some("reader"));
        assert_eq!(parsed.password.as_ref().map(Secret::expose), Some(SECRET));
    }

    #[test]
    fn a_value_given_twice_is_refused() {
        let url = format!("postgres://u:{ENCODED_SECRET}@host/db?password=other");
        let (field, message) = refused(&url);
        assert_eq!(field, "password");
        assert_no_secret(&message);

        let (field, _) = refused("postgres://u@host/db?user=v");
        assert_eq!(field, "user");
        let (field, _) = refused("postgres://host/db?sslmode=disable&sslmode=require");
        assert_eq!(field, "sslmode");
    }

    #[test]
    fn the_location_never_holds_the_password_and_parses_back() {
        let url = format!(
            "postgresql://us%40er:{ENCODED_SECRET}@host:7/d%2Fb?sslrootcert=%2Ftmp%2Fca%20x.crt"
        );
        let parsed = parsed(&url);
        let location = parsed.settings.location();
        assert_eq!(
            location,
            "postgresql://us%40er@host:7/d%2Fb?sslmode=verify-full&sslrootcert=/tmp/ca%20x.crt"
        );
        assert_no_secret(&location);
        let again = parse(&location).map(|again| (again.settings, again.password.is_none()));
        assert_eq!(again.ok(), Some((parsed.settings, true)));
    }

    #[test]
    fn every_supported_sslmode_is_read() {
        for (value, mode) in [
            ("disable", SslMode::Disable),
            ("require", SslMode::Require),
            ("verify-full", SslMode::VerifyFull),
        ] {
            let settings = parsed(&format!("postgres://h/d?sslmode={value}")).settings;
            assert_eq!(settings.ssl_mode, mode);
            assert_eq!(mode.as_str(), value);
        }
        let settings = parsed("postgres://h/d?sslmode=verify-full&sslrootcert=ca.crt").settings;
        assert_eq!(settings.ssl_root_cert.as_deref(), Some("ca.crt"));
    }

    #[test]
    fn an_unimplemented_sslmode_is_a_config_error_without_the_password() {
        for value in [
            "prefer",
            "allow",
            "verify-ca",
            "verify_full",
            "Require",
            "",
            "s3cret",
        ] {
            let url = format!("postgres://u:{ENCODED_SECRET}@h/d?sslmode={value}");
            let (field, message) = refused(&url);
            assert_eq!(field, "sslmode", "{value}");
            assert!(
                message.contains("disable, require or verify-full"),
                "{message}"
            );
            assert_no_secret(&message);
            assert_no_secret(&format!("{:?}", parse(&url)));
        }
    }

    #[test]
    fn a_root_certificate_needs_verify_full() {
        for mode in ["disable", "require"] {
            let (field, _) = refused(&format!("postgres://h/d?sslmode={mode}&sslrootcert=ca.crt"));
            assert_eq!(field, "sslrootcert");
        }
    }

    #[test]
    fn an_unknown_parameter_is_named_without_its_value() {
        let url = format!("postgres://u:{ENCODED_SECRET}@h/d?connect_timeout={ENCODED_SECRET}");
        let (field, message) = refused(&url);
        assert_eq!(field, "connect_timeout");
        assert!(message.contains("`connect_timeout`"), "{message}");
        assert_no_secret(&message);

        let (field, message) = refused(&format!("postgres://h/d?{ENCODED_SECRET}=1"));
        assert_eq!(field, "location");
        assert_no_secret(&message);
    }

    #[test]
    fn malformed_urls_are_config_errors_without_the_password() {
        for (url, expected_field) in [
            ("mysql://h/d".to_string(), "location"),
            ("postgres:/h/d".to_string(), "location"),
            (format!("postgres://u:{ENCODED_SECRET}@/d"), "host"),
            (format!("postgres://u:{ENCODED_SECRET}@a,b/d"), "host"),
            (format!("postgres://u:{ENCODED_SECRET}@%2Ftmp/d"), "host"),
            (format!("postgres://u:{ENCODED_SECRET}@h:0/d"), "port"),
            (format!("postgres://u:{ENCODED_SECRET}@h:99999/d"), "port"),
            (format!("postgres://u:{ENCODED_SECRET}@h:x/d"), "port"),
            (format!("postgres://u:{ENCODED_SECRET}@[::1/d"), "host"),
            (format!("postgres://u:{ENCODED_SECRET}@[::1]x/d"), "host"),
            (
                format!("postgres://u:{ENCODED_SECRET}@h/d#frag"),
                "location",
            ),
            (format!("postgres://u:{ENCODED_SECRET}%zz@h/d"), "password"),
            (format!("postgres://u:{ENCODED_SECRET}%ff@h/d"), "password"),
            (
                format!("postgres://u:{ENCODED_SECRET}@h/d?password=%2"),
                "password",
            ),
        ] {
            let (field, message) = refused(&url);
            assert_eq!(field, expected_field, "{url}");
            assert_no_secret(&message);
        }
    }

    #[test]
    fn an_empty_password_is_no_password() {
        assert!(parsed("postgres://u:@h/d").password.is_none());
        assert!(parsed("postgres://h/d?password=").password.is_none());
    }

    #[test]
    fn the_environment_password_is_read_only_from_pgpassword() {
        let asked = std::cell::RefCell::new(Vec::new());
        let lookup = |name: &str| {
            asked.borrow_mut().push(name.to_string());
            Some(SECRET.to_string())
        };
        let password = password_from_environment(lookup);
        assert_eq!(password.as_ref().map(Secret::expose), Some(SECRET));
        assert_eq!(asked.into_inner(), ["PGPASSWORD"]);

        assert!(password_from_environment(|_| None).is_none());
        assert!(password_from_environment(|_| Some(String::new())).is_none());
    }

    #[test]
    fn debug_of_a_parsed_url_is_redacted() {
        let parsed = parsed(&format!("postgres://u:{ENCODED_SECRET}@h/d"));
        let debug = format!("{parsed:?} {parsed:#?}");
        assert_no_secret(&debug);
        assert!(debug.contains(crate::config::REDACTED), "{debug}");
    }
}
