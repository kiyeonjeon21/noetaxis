//! The personal data scan of the Claude Code transcript fixture
//! (tests/fixtures/claude-code/, whose README records the capture and its
//! scrub).
//!
//! Every file of the fixture directory, its README included, is scanned for
//! five categories of personal data, and any hit that is not one of the
//! documented placeholders of the scrub ([`PLACEHOLDERS`], each of which the
//! README must name) fails the test:
//!
//! - email addresses: a local part, `@` and a domain whose last label is two
//!   or more letters;
//! - token shapes: Anthropic API keys and OAuth tokens (`sk-ant-`), other
//!   `sk-` keys of 20 or more characters, a bearer token of 16 or more
//!   characters after `Bearer `, a JWT (three dot-separated base64url
//!   segments, the first starting `eyJ`), and a non-empty value of a JSON
//!   field named as a token, key, secret or password;
//! - home directory paths: a path that starts with a macOS or Linux home
//!   root (`/Users/<NAME>`, `/home/<NAME>`) or a Windows one
//!   (`C:\Users\<NAME>`), and the running user's `HOME`;
//! - user names: the running user's `USER`, `LOGNAME` and the last
//!   component of `HOME` as a whole word, unless it is shorter than four
//!   characters or a generic account name of build machines
//!   ([`GENERIC_NAMES`]);
//! - account, organization and user identifiers: any UUID, a server-made ID
//!   with an Anthropic API prefix (`msg_`, `req_`, `toolu_` and others)
//!   followed by 16 or more letters and digits, a run of 12 to 64 lower case
//!   hexadecimal digits holding both a digit and a letter, and a non-empty
//!   value of a JSON field named as an account, organization, user, email or
//!   login.
//!
//! A failure names the file, the line and the category, never the text it
//! found.
//! [`the_scan_detects_a_seeded_sample_of_each_category`] shows that the scan
//! is not vacuous: a sample of each category is found, and the placeholders
//! and the scrubbed paths are not.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The placeholders the scrub wrote; a hit equal to one is allowed.
const PLACEHOLDERS: [&str; 7] = [
    "11111111-1111-4111-8111-111111111111",
    "00000000-0000-4000-8000-000000000001",
    "00000000-0000-4000-8000-000000000002",
    "00000000-0000-4000-8000-000000000003",
    "00000000-0000-4000-8000-000000000004",
    "00000000-0000-4000-8000-000000000005",
    "00000000-0000-4000-8000-000000000006",
];

/// The user names of build machines that are also common words, which the
/// user name scan skips.
const GENERIC_NAMES: [&str; 8] = [
    "root", "user", "runner", "admin", "ubuntu", "build", "nobody", "builder",
];

/// The prefixes of the IDs Anthropic's API and Claude Code make.
const ID_PREFIXES: [&str; 8] = [
    "msg_",
    "req_",
    "toolu_",
    "srvtoolu_",
    "org_",
    "user_",
    "acct_",
    "sess_",
];

/// The JSON field names, lower case without `_` and `-`, whose values are
/// tokens.
const TOKEN_FIELDS: [&str; 12] = [
    "accesstoken",
    "refreshtoken",
    "idtoken",
    "oauthtoken",
    "bearertoken",
    "sessiontoken",
    "token",
    "apikey",
    "authorization",
    "secret",
    "clientsecret",
    "password",
];

/// The JSON field names, lower case without `_` and `-`, whose values are
/// identifiers of an account, an organization or a person.
const IDENTIFIER_FIELDS: [&str; 15] = [
    "account",
    "accountid",
    "accountuuid",
    "organization",
    "organizationid",
    "organizationuuid",
    "orgid",
    "orguuid",
    "userid",
    "useruuid",
    "username",
    "email",
    "emailaddress",
    "login",
    "accountemail",
];

/// A category of personal data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    Email,
    Token,
    HomePath,
    UserName,
    Identifier,
}

impl fmt::Display for Category {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Email => "an email address",
            Self::Token => "a token shape",
            Self::HomePath => "a home directory path",
            Self::UserName => "a user name",
            Self::Identifier => "an account, organization or user identifier",
        })
    }
}

/// One finding: its category and the text found.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    category: Category,
    text: String,
}

/// What the scan looks for beside the fixed shapes: the running user's
/// names and home directory.
struct Scanner {
    names: Vec<String>,
    home: Option<String>,
}

impl Scanner {
    /// The scanner of the running user.
    fn of_running_user() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let home = var("HOME").filter(|home| home.trim_end_matches('/').len() > 1);
        let mut names: Vec<String> = [var("USER"), var("LOGNAME")]
            .into_iter()
            .flatten()
            .collect();
        if let Some(last) = home
            .as_deref()
            .and_then(|home| Path::new(home).file_name())
            .and_then(|name| name.to_str())
        {
            names.push(last.to_owned());
        }
        Self::new(names, home)
    }

    /// A scanner of the user names `names` and the home directory `home`.
    fn new(names: Vec<String>, home: Option<String>) -> Self {
        let mut names: Vec<String> = names
            .into_iter()
            .filter(|name| {
                name.chars().count() >= 4 && !GENERIC_NAMES.contains(&name.to_lowercase().as_str())
            })
            .collect();
        names.sort();
        names.dedup();
        Self { names, home }
    }

    /// Every hit of `text`, a line of a file.
    fn scan(&self, text: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        hits.extend(emails(text));
        hits.extend(tokens(text));
        hits.extend(home_paths(text));
        if let Some(home) = &self.home
            && text.contains(home.as_str())
        {
            hits.push(Hit {
                category: Category::HomePath,
                text: home.clone(),
            });
        }
        for name in &self.names {
            if contains_word(text, name) {
                hits.push(Hit {
                    category: Category::UserName,
                    text: name.clone(),
                });
            }
        }
        hits.extend(identifiers(text));
        if let Ok(value) = serde_json::from_str::<Value>(text) {
            fields(&value, &mut hits);
        }
        hits
    }
}

/// Whether `byte` may be part of a word of a path or an identifier.
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
}

/// The maximal runs of `text` whose bytes `keep` takes.
fn runs(text: &str, keep: impl Fn(u8) -> bool) -> Vec<&str> {
    text.split(|c: char| !u8::try_from(c).is_ok_and(&keep))
        .filter(|run| !run.is_empty())
        .collect()
}

/// The email addresses of `text`.
fn emails(text: &str) -> Vec<Hit> {
    let bytes = text.as_bytes();
    let mut hits = Vec::new();
    for (at, _) in text.match_indices('@') {
        let local_start = bytes[..at]
            .iter()
            .rposition(|byte| {
                !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'%' | b'+' | b'-'))
            })
            .map_or(0, |position| position + 1);
        let domain_end = bytes[at + 1..]
            .iter()
            .position(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')))
            .map_or(bytes.len(), |position| at + 1 + position);
        let domain = text[at + 1..domain_end].trim_end_matches(['.', '-']);
        let top = domain.rsplit('.').next().unwrap_or_default();
        if local_start < at
            && domain.contains('.')
            && top.len() >= 2
            && top.bytes().all(|byte| byte.is_ascii_alphabetic())
        {
            hits.push(Hit {
                category: Category::Email,
                text: format!("{}@{domain}", &text[local_start..at]),
            });
        }
    }
    hits
}

/// Whether `segment` is a base64url segment of at least four characters.
fn is_base64url(segment: &str) -> bool {
    segment.len() >= 4
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// The token shapes of `text`.
fn tokens(text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    let token = |text: &str| Hit {
        category: Category::Token,
        text: text.to_owned(),
    };
    for run in runs(text, is_word_byte) {
        let anthropic = run.starts_with("sk-ant-");
        let other_key = run.starts_with("sk-") && run.len() >= 23;
        let parts: Vec<&str> = run.split('.').collect();
        let jwt = parts.len() >= 3
            && parts[0].starts_with("eyJ")
            && parts[..3].iter().all(|part| is_base64url(part));
        if anthropic || other_key || jwt {
            hits.push(token(run));
        }
    }
    let lower = text.to_ascii_lowercase();
    for (start, _) in lower.match_indices("bearer ") {
        let rest = &text[start + "bearer ".len()..];
        let end = rest
            .bytes()
            .position(|byte| {
                !(byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-'))
            })
            .unwrap_or(rest.len());
        if end >= 16 {
            hits.push(token(&rest[..end]));
        }
    }
    hits
}

/// The paths of `text` under a home root.
fn home_paths(text: &str) -> Vec<Hit> {
    let bytes = text.as_bytes();
    let mut hits = Vec::new();
    for root in ["/Users/", "/home/", "C:\\Users\\", "c:\\users\\"] {
        for (start, _) in text.match_indices(root) {
            let rooted =
                start == 0 || !(is_word_byte(bytes[start - 1]) || bytes[start - 1] == b'/');
            let rest = &text[start + root.len()..];
            let name_end = rest
                .bytes()
                .position(|byte| !is_word_byte(byte))
                .unwrap_or(rest.len());
            let name = &rest[..name_end];
            if rooted && name.bytes().any(|byte| byte.is_ascii_alphanumeric()) {
                hits.push(Hit {
                    category: Category::HomePath,
                    text: format!("{root}{name}"),
                });
            }
        }
    }
    hits
}

/// Whether `text` holds `word`, in any case, between bytes that are not
/// letters or digits.
fn contains_word(text: &str, word: &str) -> bool {
    let text = text.to_lowercase();
    let word = word.to_lowercase();
    let bytes = text.as_bytes();
    text.match_indices(&word).any(|(start, _)| {
        let end = start + word.len();
        (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
            && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric())
    })
}

/// Whether `text` is a UUID, in either case.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// The account, organization and user identifiers of `text`.
fn identifiers(text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    let identifier = |text: &str| Hit {
        category: Category::Identifier,
        text: text.to_owned(),
    };
    let bytes = text.as_bytes();
    for start in 0..bytes.len().saturating_sub(35) {
        let bounded = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let end = start + 36;
        let ends = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if bounded && ends && text.is_char_boundary(start) && text.is_char_boundary(end) {
            let candidate = &text[start..end];
            if is_uuid(candidate) {
                hits.push(identifier(candidate));
            }
        }
    }
    for run in runs(text, |byte| byte.is_ascii_alphanumeric() || byte == b'_') {
        for prefix in ID_PREFIXES {
            if let Some(rest) = run.strip_prefix(prefix)
                && rest.len() >= 16
                && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
            {
                hits.push(identifier(run));
            }
        }
    }
    for run in runs(text, |byte| byte.is_ascii_alphanumeric()) {
        let hex = (12..=64).contains(&run.len())
            && run
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && run.bytes().any(|byte| byte.is_ascii_digit())
            && run.bytes().any(|byte| byte.is_ascii_lowercase());
        if hex {
            hits.push(identifier(run));
        }
    }
    hits
}

/// The hits of the fields of `value` named as tokens or identifiers whose
/// value is not empty.
fn fields(value: &Value, hits: &mut Vec<Hit>) {
    match value {
        Value::Object(object) => {
            for (name, field) in object {
                let normalized: String = name
                    .chars()
                    .filter(|c| !matches!(c, '_' | '-'))
                    .collect::<String>()
                    .to_lowercase();
                let filled = match field {
                    Value::String(text) => !text.is_empty(),
                    Value::Number(_) => true,
                    _ => false,
                };
                let category = if TOKEN_FIELDS.contains(&normalized.as_str()) {
                    Some(Category::Token)
                } else if IDENTIFIER_FIELDS.contains(&normalized.as_str()) {
                    Some(Category::Identifier)
                } else {
                    None
                };
                if let Some(category) = category
                    && filled
                {
                    hits.push(Hit {
                        category,
                        text: match field {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        },
                    });
                }
                fields(field, hits);
            }
        }
        Value::Array(items) => {
            for item in items {
                fields(item, hits);
            }
        }
        _ => {}
    }
}

/// The fixture directory.
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-code")
}

/// The hits of `text` that are not documented placeholders.
fn undocumented(scanner: &Scanner, text: &str) -> Vec<Hit> {
    scanner
        .scan(text)
        .into_iter()
        .filter(|hit| !PLACEHOLDERS.contains(&hit.text.as_str()))
        .collect()
}

#[test]
fn every_fixture_file_is_free_of_personal_data() {
    let scanner = Scanner::of_running_user();
    let mut files: Vec<PathBuf> = fs::read_dir(fixture_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    let names: Vec<&str> = files
        .iter()
        .map(|file| file.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(names, ["README.md", "transcript.jsonl"]);
    let mut found = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        for (number, line) in text.lines().enumerate() {
            for hit in undocumented(&scanner, line) {
                found.push(format!(
                    "{}:{}: {}",
                    file.file_name().unwrap().to_string_lossy(),
                    number + 1,
                    hit.category
                ));
            }
        }
    }
    assert!(found.is_empty(), "undocumented personal data: {found:#?}");

    // Every placeholder is documented in the README's scrub record, the
    // UUIDs of the lines as the ends of their range, and the transcript holds
    // each of them.
    let readme = fs::read_to_string(fixture_dir().join("README.md")).unwrap();
    let transcript = fs::read_to_string(fixture_dir().join("transcript.jsonl")).unwrap();
    for placeholder in [PLACEHOLDERS[0], PLACEHOLDERS[1], PLACEHOLDERS[6]] {
        assert!(
            readme.contains(placeholder),
            "{placeholder} is not documented"
        );
    }
    for placeholder in PLACEHOLDERS {
        assert!(
            transcript.contains(placeholder),
            "{placeholder} is not in the transcript"
        );
    }
    for line in transcript.lines() {
        let value: Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["session_id"], PLACEHOLDERS[0], "{line}");
    }
}

#[test]
fn the_scan_detects_a_seeded_sample_of_each_category() {
    let scanner = Scanner::new(
        vec!["jdoe".to_owned(), "root".to_owned(), "ab".to_owned()],
        Some("/srv/people/jdoe".to_owned()),
    );
    let categories = |text: &str| -> Vec<Category> {
        undocumented(&scanner, text)
            .into_iter()
            .map(|hit| hit.category)
            .collect()
    };
    let has = |text: &str, category: Category| {
        assert!(
            categories(text).contains(&category),
            "{category} is not found in {text:?}"
        );
    };
    // The token samples are assembled so that no source holds one whole.
    let api_key = format!("{}{}", concat!("sk-", "ant-", "api03-"), "Ab1".repeat(14));
    let oauth = format!("{}{}", concat!("sk-", "ant-", "oat01-"), "Zx9".repeat(14));
    let other_key = format!("{}{}", "sk-", "proj".repeat(6));
    let jwt = concat!(
        "eyJ",
        "hbGciOiJIUzI1NiJ9",
        ".eyJzdWIiOiIxMjM0In0",
        ".c2lnbmF0dXJlLXZhbHVl"
    );

    has("write to jane.doe@example.com today", Category::Email);
    has(
        r#"{"email_hint":"a.b+c@mail.example.org"}"#,
        Category::Email,
    );
    for sample in [
        format!(r#"{{"key":"{api_key}"}}"#),
        format!("token {oauth} here"),
        format!("key={other_key}"),
        "Authorization: Bearer abcdefghij0123456789".to_owned(),
        format!(r#"{{"id_token":"{jwt}"}}"#),
        r#"{"refresh_token":"opaque"}"#.to_owned(),
        r#"{"apiKey":"opaque"}"#.to_owned(),
    ] {
        has(&sample, Category::Token);
    }
    for sample in [
        r#"{"cwd":"/Users/jane/project"}"#,
        "at /home/jane/.claude/settings.json",
        r"C:\Users\jane\AppData",
        "under /srv/people/jdoe/work",
    ] {
        has(sample, Category::HomePath);
    }
    has("-Srv-people-jdoe-work", Category::UserName);
    has("signed in as JDoe.", Category::UserName);
    for sample in [
        r#"{"uuid":"3f2c1a9e-5b7d-4e8f-a1c2-d3e4f5a6b7c8"}"#,
        "msg_01AbCdEfGhIjKlMnOpQrStUv",
        r#"{"request_id":"req_011CabcdefGHIJKLmnopqrs"}"#,
        "toolu_01XyZabcdefghijklmnopq",
        r#"{"usageScopes":{"others":{"9a8b7c6d5e4f":{}}}}"#,
        r#"{"account_uuid":"someone"}"#,
        r#"{"organizationId":42}"#,
        r#"{"user_id":"u1"}"#,
    ] {
        has(sample, Category::Identifier);
    }

    // The placeholders, the scrubbed paths and the shapes of the transcript
    // that are no personal data are not hits.
    let clean = json!({
        "type": "system",
        "subtype": "init",
        "cwd": "/scrubbed/work",
        "session_id": PLACEHOLDERS[0],
        "uuid": PLACEHOLDERS[3],
        "memory_paths": {"auto": "/scrubbed/home/.claude/projects/scrubbed/memory/"},
        "messaging_socket_path": "/scrubbed/socket",
        "message": {"id": "msg_scrubbed_1", "content": [{"id": "toolu_scrubbed_1"}]},
        "request_id": "req_scrubbed_2",
        "apiKeySource": "none",
        "capabilities": ["msg_lifecycle_v1", "mcp__noetaxis__execute_query"],
        "role": "user",
        "user_message": "root ab",
        "total_cost_usd": 0.154_150_8,
        "credential_expires_at": "1970-01-01T00:00:00.000Z",
        "text": "It printed `noetaxis-capture`. Bearer short",
    })
    .to_string();
    assert_eq!(undocumented(&scanner, &clean), []);
    assert_eq!(
        undocumented(&scanner, "/scrubbed/home/x and user@localhost"),
        []
    );
}
