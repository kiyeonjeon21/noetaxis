//! The client-side read-only check: a small lexer of PostgreSQL's SQL syntax and an
//! allowlist of statements.
//!
//! The rules this code follows are documented on the [`postgres`](super) module.
//! It runs before anything is sent to the server and needs no server to test.

use crate::error::{Error, Result};

/// The keywords a statement may start with.
const LEADING: [&str; 6] = ["SELECT", "WITH", "VALUES", "TABLE", "SHOW", "EXPLAIN"];

/// Keywords refused anywhere outside quotes and comments, because a statement
/// holding them writes or locks rows: a data-modifying `WITH`, `SELECT ... INTO`
/// or `SELECT ... FOR UPDATE`.
const WRITING: [&str; 5] = ["INSERT", "UPDATE", "DELETE", "MERGE", "INTO"];

/// The keywords that make `EXPLAIN` run the statement it explains.
const ANALYZE: [&str; 2] = ["ANALYZE", "ANALYSE"];

/// The keywords the statement that `EXPLAIN` explains may start with: the forms
/// of a query, which leave out `CREATE TABLE ... AS`, `CREATE MATERIALIZED VIEW`,
/// `REFRESH MATERIALIZED VIEW`, `EXECUTE` and `DECLARE`.
const EXPLAINABLE: [&str; 4] = ["SELECT", "WITH", "VALUES", "TABLE"];

/// The words of the legacy `EXPLAIN [ANALYZE] [VERBOSE]` form, which come
/// between `EXPLAIN` and the statement it explains.
const LEGACY_OPTIONS: [&str; 3] = ["ANALYZE", "ANALYSE", "VERBOSE"];

/// One significant piece of SQL: everything but whitespace and comments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lexeme<'a> {
    /// An unquoted identifier or keyword, as written.
    Word(&'a str),
    /// A statement separator.
    Semicolon,
    /// Anything else: a literal, a quoted identifier, a parameter, a number or
    /// an operator, as written.
    Other(&'a str),
}

/// Splits SQL into [`Lexeme`]s the way PostgreSQL's lexer does with
/// `standard_conforming_strings` on, as far as statement boundaries and
/// keywords are concerned.
struct Lexer<'a> {
    sql: &'a str,
    position: usize,
}

impl<'a> Lexer<'a> {
    fn new(sql: &'a str) -> Self {
        Self { sql, position: 0 }
    }

    fn byte(&self, offset: usize) -> Option<u8> {
        self.sql.as_bytes().get(self.position + offset).copied()
    }

    /// The next lexeme and the byte offset just after it, or `None` at the end.
    ///
    /// An unterminated comment, quoted string, quoted identifier or
    /// dollar-quoted string is [`Error::ReadOnly`]: the check cannot know where
    /// the statement ends.
    fn next_lexeme(&mut self) -> Result<Option<(Lexeme<'a>, usize)>> {
        loop {
            let Some(byte) = self.byte(0) else {
                return Ok(None);
            };
            let start = self.position;
            match byte {
                b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => self.position += 1,
                b'-' if self.byte(1) == Some(b'-') => self.skip_line_comment(),
                b'/' if self.byte(1) == Some(b'*') => self.skip_block_comment()?,
                b';' => {
                    self.position += 1;
                    return Ok(Some((Lexeme::Semicolon, self.position)));
                }
                b'\'' => {
                    self.skip_string(false)?;
                    return Ok(Some(self.other(start)));
                }
                b'"' => {
                    self.skip_quoted_identifier()?;
                    return Ok(Some(self.other(start)));
                }
                b'$' => {
                    self.skip_dollar()?;
                    return Ok(Some(self.other(start)));
                }
                byte if is_identifier_start(byte) => {
                    while self.byte(0).is_some_and(is_identifier_continue) {
                        self.position += 1;
                    }
                    let word = &self.sql[start..self.position];
                    // `E'...'` is an escape string, in which a backslash escapes a quote.
                    if word.eq_ignore_ascii_case("e") && self.byte(0) == Some(b'\'') {
                        self.skip_string(true)?;
                        return Ok(Some(self.other(start)));
                    }
                    return Ok(Some((Lexeme::Word(word), self.position)));
                }
                _ => {
                    // A digit, an operator or punctuation; every byte of a multi-byte
                    // character is an identifier byte, so this is always one ASCII byte.
                    self.position += 1;
                    return Ok(Some(self.other(start)));
                }
            }
        }
    }

    fn other(&self, start: usize) -> (Lexeme<'a>, usize) {
        (
            Lexeme::Other(&self.sql[start..self.position]),
            self.position,
        )
    }

    /// Skips `--` up to and including the end of the line, which is a `\n` or a
    /// `\r` in PostgreSQL.
    fn skip_line_comment(&mut self) {
        while let Some(byte) = self.byte(0) {
            self.position += 1;
            if is_newline(byte) {
                break;
            }
        }
    }

    /// Skips a `/* ... */` comment, which nests in PostgreSQL.
    fn skip_block_comment(&mut self) -> Result<()> {
        self.position += 2;
        let mut depth = 1_usize;
        loop {
            match (self.byte(0), self.byte(1)) {
                (Some(b'/'), Some(b'*')) => {
                    depth += 1;
                    self.position += 2;
                }
                (Some(b'*'), Some(b'/')) => {
                    depth -= 1;
                    self.position += 2;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                (Some(_), _) => self.position += 1,
                (None, _) => return Err(unterminated("comment")),
            }
        }
    }

    /// Skips a quoted string starting at the current `'`, in which `''` is a quote,
    /// and with `escapes`, a backslash escapes the next character.
    ///
    /// A segment continued on a later line (see [`Lexer::continuation`]) is part
    /// of the same string and is read in the same mode, so the continuation of
    /// an `E'...'` string keeps its escapes, as in PostgreSQL.
    fn skip_string(&mut self, escapes: bool) -> Result<()> {
        self.position += 1;
        loop {
            match self.byte(0) {
                None => return Err(unterminated("quoted string")),
                Some(b'\'') if self.byte(1) == Some(b'\'') => self.position += 2,
                Some(b'\'') => {
                    self.position += 1;
                    match self.continuation() {
                        Some(quote) => self.position += quote + 1,
                        None => return Ok(()),
                    }
                }
                Some(b'\\') if escapes => {
                    if self.byte(1).is_none() {
                        return Err(unterminated("quoted string"));
                    }
                    self.position += 2;
                }
                Some(_) => self.position += 1,
            }
        }
    }

    /// After the closing quote of a string, the offset of the `'` that continues
    /// the same string, or `None` when the string ends here.
    ///
    /// PostgreSQL joins two string segments separated only by whitespace that
    /// holds at least one newline, where a `--` comment counts as whitespace and
    /// a `/* */` comment does not (`quotecontinue` in its `scan.l`):
    /// `'a'\n'b'` and `'a' -- note\n'b'` are the one string `ab`.
    fn continuation(&self) -> Option<usize> {
        let mut offset = 0;
        let mut newline = false;
        loop {
            match (self.byte(offset), self.byte(offset + 1)) {
                (Some(b'\''), _) if newline => return Some(offset),
                (Some(byte), _) if is_newline(byte) => {
                    newline = true;
                    offset += 1;
                }
                (Some(b' ' | b'\t' | 0x0b | 0x0c), _) => offset += 1,
                (Some(b'-'), Some(b'-')) => {
                    // The comment runs to the end of the line, and the newline that
                    // ends it is read on the next turn; at the end of the SQL no
                    // quote follows.
                    offset += 2;
                    while self.byte(offset).is_some_and(|byte| !is_newline(byte)) {
                        offset += 1;
                    }
                }
                _ => return None,
            }
        }
    }

    /// Skips a `"quoted identifier"`, in which `""` is a quote.
    fn skip_quoted_identifier(&mut self) -> Result<()> {
        self.position += 1;
        loop {
            match self.byte(0) {
                None => return Err(unterminated("quoted identifier")),
                Some(b'"') if self.byte(1) == Some(b'"') => self.position += 2,
                Some(b'"') => {
                    self.position += 1;
                    return Ok(());
                }
                Some(_) => self.position += 1,
            }
        }
    }

    /// Skips what starts with `$`: a parameter such as `$1`, a dollar-quoted
    /// string such as `$$...$$` or `$tag$...$tag$`, or a lone `$`.
    fn skip_dollar(&mut self) -> Result<()> {
        self.position += 1;
        if self.byte(0).is_some_and(|byte| byte.is_ascii_digit()) {
            while self.byte(0).is_some_and(|byte| byte.is_ascii_digit()) {
                self.position += 1;
            }
            return Ok(());
        }
        let tag_start = self.position;
        if self.byte(0).is_some_and(is_identifier_start) {
            while self.byte(0).is_some_and(is_dollar_tag_continue) {
                self.position += 1;
            }
        }
        if self.byte(0) != Some(b'$') {
            // Not a dollar quote: PostgreSQL reads the `$` alone, and so does this.
            self.position = tag_start;
            return Ok(());
        }
        self.position += 1;
        let delimiter = &self.sql[tag_start - 1..self.position];
        match self.sql[self.position..].find(delimiter) {
            Some(offset) => {
                self.position += offset + delimiter.len();
                Ok(())
            }
            None => Err(unterminated("dollar-quoted string")),
        }
    }
}

/// A byte that ends a line for PostgreSQL's lexer: `\n` or `\r`.
fn is_newline(byte: u8) -> bool {
    byte == b'\n' || byte == b'\r'
}

/// `A-Z`, `a-z`, `_` or any byte of a multi-byte character, as in PostgreSQL.
fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

/// An identifier byte after the first: also a digit or `$`.
fn is_identifier_continue(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit() || byte == b'$'
}

/// A dollar-quote tag byte after the first: also a digit, but never `$`.
fn is_dollar_tag_continue(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit()
}

fn unterminated(what: &str) -> Error {
    Error::read_only(format!(
        "the SQL holds an unterminated {what}, so where the statement ends cannot be checked"
    ))
}

/// A keyword as it may appear in a message: upper-cased when it is a short plain
/// word, otherwise `None`.
fn keyword(word: &str) -> Option<String> {
    (!word.is_empty()
        && word.len() <= 32
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic() || byte == b'_'))
    .then(|| word.to_ascii_uppercase())
}

fn is_one_of(keywords: &[&str], word: &str) -> bool {
    keywords
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(word))
}

/// Whether `lexemes` start a query `EXPLAIN` may explain: one of
/// [`EXPLAINABLE`], or an opening parenthesis, which only a query can follow.
fn starts_query(lexemes: &[Lexeme<'_>]) -> bool {
    match lexemes.first() {
        Some(Lexeme::Other("(")) => true,
        Some(Lexeme::Word(word)) => is_one_of(&EXPLAINABLE, word),
        _ => false,
    }
}

/// Checks the statement `EXPLAIN` explains, given the lexemes of a statement
/// that starts with `EXPLAIN`.
///
/// After the optional parenthesized option list and the legacy words of
/// [`LEGACY_OPTIONS`], the statement must start a query (see [`starts_query`]).
/// A quoted identifier in the option list is refused, because PostgreSQL reads
/// `"analyze"` or `U&"analyze"` as the `ANALYZE` option.
fn check_explain(lexemes: &[Lexeme<'_>]) -> Result<()> {
    let explain = lexemes
        .iter()
        .position(|lexeme| *lexeme != Lexeme::Other("("))
        .unwrap_or(lexemes.len());
    let mut rest = lexemes.get(explain + 1..).unwrap_or_default();
    if rest.first() == Some(&Lexeme::Other("(")) && !starts_query(rest.get(1..).unwrap_or_default())
    {
        let close = rest
            .iter()
            .position(|lexeme| *lexeme == Lexeme::Other(")"))
            .unwrap_or(rest.len());
        let quoted = rest
            .get(1..close)
            .unwrap_or_default()
            .iter()
            .any(|lexeme| matches!(lexeme, Lexeme::Other(text) if text.starts_with('"')));
        if quoted {
            return Err(Error::read_only(
                "EXPLAIN options cannot be written in double quotes, because a quoted \
                 ANALYZE runs the statement it explains",
            ));
        }
        rest = rest.get(close + 1..).unwrap_or_default();
    }
    while let Some(Lexeme::Word(word)) = rest.first()
        && is_one_of(&LEGACY_OPTIONS, word)
    {
        rest = rest.get(1..).unwrap_or_default();
    }
    if starts_query(rest) {
        return Ok(());
    }
    let found = match rest.first() {
        Some(Lexeme::Word(word)) => keyword(word),
        _ => None,
    };
    Err(Error::read_only(format!(
        "EXPLAIN can only explain a statement starting with {}{}",
        EXPLAINABLE.join(", "),
        found
            .map(|word| format!(", not {word}"))
            .unwrap_or_default()
    )))
}

/// Checks that `sql` is a single read-only statement and returns it without
/// anything after its end: a trailing `;` and the whitespace, comments and
/// further `;` after it.
///
/// A refused statement is [`Error::ReadOnly`]; SQL that holds no statement at
/// all is [`Error::Query`].
/// See the module documentation of [`postgres`](super) for the rules.
pub(super) fn check(sql: &str) -> Result<&str> {
    let mut lexer = Lexer::new(sql);
    let mut leading = None;
    let mut writing = None;
    let mut analyze = false;
    let mut statement_end = None;
    let mut ended = false;
    let mut lexemes = Vec::new();

    while let Some((lexeme, end)) = lexer.next_lexeme()? {
        if lexeme == Lexeme::Semicolon {
            ended = true;
            continue;
        }
        if ended {
            return Err(Error::read_only("only a single statement can run"));
        }
        statement_end = Some(end);
        lexemes.push(lexeme);
        if leading.is_none() && lexeme != Lexeme::Other("(") {
            leading = Some(lexeme);
        }
        if let Lexeme::Word(word) = lexeme {
            if writing.is_none()
                && WRITING
                    .iter()
                    .any(|keyword| keyword.eq_ignore_ascii_case(word))
            {
                writing = Some(word);
            }
            analyze |= ANALYZE
                .iter()
                .any(|keyword| keyword.eq_ignore_ascii_case(word));
        }
    }

    let Some(statement_end) = statement_end else {
        return Err(Error::Query {
            message: "the SQL holds no statement".into(),
            source: None,
        });
    };
    let leading = match leading {
        Some(Lexeme::Word(word)) => word,
        _ => "",
    };
    if !LEADING
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(leading))
    {
        return Err(Error::read_only(format!(
            "only a statement starting with {} can run{}",
            LEADING.join(", "),
            keyword(leading)
                .map(|word| format!(", not {word}"))
                .unwrap_or_default()
        )));
    }
    if let Some(word) = writing {
        return Err(Error::read_only(format!(
            "the statement holds the keyword {}, which writes or locks rows, so it cannot \
             run; write a column or table of that name in double quotes",
            keyword(word).unwrap_or_default()
        )));
    }
    if analyze && leading.eq_ignore_ascii_case("EXPLAIN") {
        return Err(Error::read_only(
            "EXPLAIN ANALYZE runs the statement it explains; only EXPLAIN without ANALYZE \
             can run, and a column of that name must be written in double quotes",
        ));
    }
    if leading.eq_ignore_ascii_case("EXPLAIN") {
        check_explain(&lexemes)?;
    }
    Ok(&sql[..statement_end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted(sql: &str) -> &str {
        match check(sql) {
            Ok(statement) => statement,
            Err(error) => panic!("{sql:?} was refused: {error}"),
        }
    }

    fn refused(sql: &str) -> String {
        match check(sql) {
            Err(Error::ReadOnly { message }) => message,
            other => panic!("{sql:?} was not refused with Error::ReadOnly: {other:?}"),
        }
    }

    #[test]
    fn read_only_statements_are_accepted_unchanged() {
        for sql in [
            "SELECT 1",
            "select id from shop.customers",
            "  SELECT 1  ",
            "WITH x AS (SELECT 1 AS n) SELECT n FROM x",
            "WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM t) SELECT n FROM t",
            "VALUES (1, 'a'), (2, 'b')",
            "TABLE shop.customers",
            "SHOW default_transaction_read_only",
            "EXPLAIN SELECT 1",
            "(SELECT 1) UNION (SELECT 2)",
            "SELECT insert_count, updated_at, into_x FROM t",
            "SELECT $1::int",
            "SELECT a$b FROM t",
            "SELECT 1-2, 3/4, 5 * 6",
        ] {
            assert_eq!(accepted(sql), sql.trim_end(), "{sql}");
        }
    }

    #[test]
    fn semicolons_and_keywords_inside_string_literals_are_text() {
        for sql in [
            "SELECT 'a; b' AS s",
            "SELECT 'DELETE FROM t; DROP TABLE t' AS s",
            "SELECT 'it''s; DELETE FROM t' AS s",
            "SELECT E'it\\'s; DELETE FROM t' AS s",
            "SELECT e'\\\\'",
            "SELECT U&'d\\0061t; INSERT' AS s",
            "SELECT B'0101', X'1F', N'nat; UPDATE'",
            // An E string: the backslash escapes the quote, so all of this is one string.
            "SELECT E'\\'; DELETE FROM t; --'",
        ] {
            assert_eq!(accepted(sql), sql, "{sql}");
        }
    }

    #[test]
    fn a_backslash_does_not_escape_a_quote_in_a_standard_string() {
        // With standard_conforming_strings on, the string is '\', so a DELETE follows.
        let message = refused("SELECT '\\'; DELETE FROM t; --'");
        assert_eq!(message, "only a single statement can run");
    }

    #[test]
    fn a_string_continued_on_a_later_line_keeps_the_mode_of_its_first_segment() {
        // PostgreSQL joins segments separated by whitespace holding a newline, and a
        // continued E string keeps its escapes: `\'` is a quote, so the string
        // closes before the `;` and a DELETE follows.
        for sql in [
            "SELECT E'a'\n'\\'' ; DELETE FROM shop.audit_log ; --'",
            "SELECT E'a' -- note\n'\\'' ; DELETE FROM shop.audit_log ; --'",
            "SELECT E'a'\n-- note\n  '\\'' ; DELETE FROM shop.audit_log ; --'",
            "SELECT E'a'\r'\\'' ; DELETE FROM shop.audit_log ; --'",
            "SELECT E'a' -- note\r'\\'' ; DELETE FROM shop.audit_log ; --'",
            "SELECT E'a'\x0b\n\x0c '\\'' ; DELETE FROM shop.audit_log ; --'",
            "SELECT E'a'\n'b'\n\n'\\'' ; DELETE FROM shop.audit_log ; --'",
        ] {
            assert_eq!(refused(sql), "only a single statement can run", "{sql:?}");
        }
        // Without a second statement, the continued E string is one string.
        for sql in [
            "SELECT E'a'\n'\\'; DELETE FROM t; --'",
            "SELECT E'a' -- note\n'\\'; DELETE FROM t; --'",
            "SELECT E'a'\n-- note\n'\\'; DELETE FROM t; --'",
            "SELECT E'a'\n'b'\n\n  'c'",
        ] {
            assert_eq!(accepted(sql), sql, "{sql:?}");
        }
        // A standard string stays standard on its later lines.
        assert_eq!(
            refused("SELECT 'a'\n'\\'; DELETE FROM t; --'"),
            "only a single statement can run"
        );
        assert_eq!(accepted("SELECT 'a'\n'b''c'"), "SELECT 'a'\n'b''c'");
    }

    #[test]
    fn a_string_is_not_continued_without_a_newline_or_across_a_block_comment() {
        // These segments are separate strings, so the second one has no escapes.
        for sql in [
            "SELECT E'a' '\\'; DELETE FROM t; --'",
            "SELECT E'a' /* c */\n'\\'; DELETE FROM t; --'",
            "SELECT E'a'\n/* c */ '\\'; DELETE FROM t; --'",
        ] {
            assert_eq!(refused(sql), "only a single statement can run", "{sql:?}");
        }
        // A comment or a newline at the end of the SQL continues nothing.
        assert_eq!(accepted("SELECT E'a' -- note"), "SELECT E'a'");
        assert_eq!(accepted("SELECT E'a'\n"), "SELECT E'a'");
    }

    #[test]
    fn a_carriage_return_ends_a_line_comment() {
        assert_eq!(
            refused("SELECT 1 --\r; DELETE FROM t"),
            "only a single statement can run"
        );
        assert_eq!(accepted("-- note\rSELECT 1\r"), "-- note\rSELECT 1");
    }

    #[test]
    fn quoted_identifiers_are_never_keywords() {
        for sql in [
            "SELECT \"update\", \"delete;\", \"INTO\" FROM \"insert\"",
            "SELECT \"a\"\"; DELETE FROM t\" FROM t",
            "SELECT U&\"d\\0061t\" FROM t",
        ] {
            assert_eq!(accepted(sql), sql, "{sql}");
        }
    }

    #[test]
    fn dollar_quoted_text_is_text() {
        for sql in [
            "SELECT $$; DELETE FROM t$$",
            "SELECT $tag$ $$ ; INSERT INTO t VALUES (1) $tag$",
            "SELECT $a$ $A$ ; UPDATE t SET x = 1 $a$",
            "SELECT $_1$x;y$_1$",
        ] {
            assert_eq!(accepted(sql), sql, "{sql}");
        }
    }

    #[test]
    fn comments_are_skipped() {
        for (sql, statement) in [
            ("SELECT 1 -- ; DELETE FROM t", "SELECT 1"),
            (
                "/* ; DROP TABLE t */ SELECT 1",
                "/* ; DROP TABLE t */ SELECT 1",
            ),
            ("-- INSERT INTO t\nSELECT 1", "-- INSERT INTO t\nSELECT 1"),
            (
                "/* outer /* inner ; DELETE */ still ; UPDATE */ SELECT 1",
                "/* outer /* inner ; DELETE */ still ; UPDATE */ SELECT 1",
            ),
            ("SELECT 1 /* INTO */ + 2", "SELECT 1 /* INTO */ + 2"),
            ("SELECT 1--2", "SELECT 1"),
        ] {
            assert_eq!(accepted(sql), statement, "{sql}");
        }
    }

    #[test]
    fn a_trailing_semicolon_ends_the_statement_and_is_not_sent() {
        assert_eq!(accepted("SELECT 1;"), "SELECT 1");
        assert_eq!(accepted("SELECT 1 ;  "), "SELECT 1");
        assert_eq!(accepted("SELECT 1; -- done\n"), "SELECT 1");
        assert_eq!(accepted("SELECT 1; /* done */ ;\n;"), "SELECT 1");
        assert_eq!(accepted("SELECT 'x;' ; "), "SELECT 'x;'");
        assert_eq!(
            accepted("/* lead */ SELECT 1 /* tail */"),
            "/* lead */ SELECT 1"
        );
    }

    #[test]
    fn a_write_behind_a_leading_comment_is_refused() {
        for (sql, keyword) in [
            ("/* harmless */ DELETE FROM t", "DELETE"),
            ("-- SELECT\nINSERT INTO t VALUES (1)", "INSERT"),
            ("/* a /* nested */ comment */ UPDATE t SET x = 1", "UPDATE"),
        ] {
            let message = refused(sql);
            assert!(message.contains(&format!("not {keyword}")), "{message}");
        }
    }

    #[test]
    fn a_data_modifying_with_is_refused() {
        for (sql, keyword) in [
            (
                "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
                "DELETE",
            ),
            (
                "WITH i AS (INSERT INTO t VALUES (1) RETURNING *) SELECT 1",
                "INSERT",
            ),
            (
                "WITH u AS (UPDATE t SET x = 1 RETURNING x) SELECT x FROM u",
                "UPDATE",
            ),
            (
                "with m as (merge into t using s on true when matched then do nothing) select 1",
                "MERGE",
            ),
        ] {
            let message = refused(sql);
            assert!(message.contains(&format!("keyword {keyword}")), "{message}");
        }
    }

    #[test]
    fn select_into_and_row_locks_are_refused() {
        assert!(refused("SELECT * INTO new_table FROM t").contains("keyword INTO"));
        assert!(refused("SELECT * FROM t FOR UPDATE").contains("keyword UPDATE"));
        assert!(refused("SELECT * FROM t FOR NO KEY UPDATE").contains("keyword UPDATE"));
        assert!(refused("SELECT shop.delete FROM shop").contains("double quotes"));
    }

    #[test]
    fn a_second_statement_is_refused() {
        for sql in [
            "SELECT 1; DELETE FROM t",
            "SELECT 1; SELECT 2",
            "SELECT 1 /* ; */; DELETE FROM t",
            "SELECT 1 -- comment\n; DELETE FROM t",
            "SELECT 1 /* comment */ ; INSERT INTO t VALUES (1)",
            "SELECT $$x$$; DELETE FROM t",
            "SELECT $q$ ; $q$; DROP TABLE t",
            "SELECT 'a'; DROP TABLE t",
            "SELECT \"x\"; DROP TABLE t",
            "; SELECT 1",
        ] {
            assert_eq!(refused(sql), "only a single statement can run", "{sql}");
        }
    }

    #[test]
    fn statements_outside_the_allowlist_are_refused() {
        for (sql, keyword) in [
            ("INSERT INTO t VALUES (1)", "INSERT"),
            ("UPDATE t SET x = 1", "UPDATE"),
            ("DELETE FROM t", "DELETE"),
            (
                "MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
                "MERGE",
            ),
            ("CREATE TABLE t (x int)", "CREATE"),
            ("ALTER TABLE t ADD COLUMN y int", "ALTER"),
            ("DROP TABLE t", "DROP"),
            ("TRUNCATE t", "TRUNCATE"),
            ("COPY t FROM STDIN", "COPY"),
            ("SET default_transaction_read_only = off", "SET"),
            ("RESET ALL", "RESET"),
            ("BEGIN", "BEGIN"),
            ("COMMIT", "COMMIT"),
            ("CALL p()", "CALL"),
            ("DO $$ BEGIN END $$", "DO"),
            ("LOCK TABLE t", "LOCK"),
            ("GRANT SELECT ON t TO PUBLIC", "GRANT"),
            ("VACUUM", "VACUUM"),
            ("PREPARE p AS SELECT 1", "PREPARE"),
        ] {
            let message = refused(sql);
            assert!(
                message.starts_with(
                    "only a statement starting with SELECT, WITH, VALUES, TABLE, SHOW, EXPLAIN can run"
                ),
                "{message}"
            );
            assert!(message.ends_with(&format!("not {keyword}")), "{message}");
        }
        assert!(!refused("'text'").contains(", not"));
        assert!(!refused("1 + 1").contains(", not"));
    }

    #[test]
    fn explain_analyze_is_refused() {
        for sql in [
            "EXPLAIN ANALYZE SELECT 1",
            "explain (analyse, buffers) select 1",
            "EXPLAIN (ANALYZE true) SELECT 1",
        ] {
            assert!(refused(sql).starts_with("EXPLAIN ANALYZE"), "{sql}");
        }
        assert!(refused("EXPLAIN ANALYZE DELETE FROM t").contains("keyword DELETE"));

        // PostgreSQL reads a quoted option name as the option, so `"analyze"` is ANALYZE.
        for sql in [
            "EXPLAIN (\"analyze\") SELECT 1",
            "EXPLAIN (\"ANALYZE\" true) CREATE TABLE t AS SELECT 1",
            "EXPLAIN (U&\"analyze\") SELECT 1",
            "EXPLAIN (U&\"\\0061nalyze\" on) CREATE TABLE t AS SELECT 1",
            "EXPLAIN (COSTS false, \"verbose\") SELECT 1",
        ] {
            assert_eq!(
                refused(sql),
                "EXPLAIN options cannot be written in double quotes, because a quoted \
                 ANALYZE runs the statement it explains",
                "{sql}"
            );
        }

        // Only a query can be explained, whatever the options are.
        for (sql, keyword) in [
            ("EXPLAIN CREATE TABLE t AS SELECT 1", "CREATE"),
            ("EXPLAIN (COSTS false) CREATE TABLE t AS SELECT 1", "CREATE"),
            (
                "EXPLAIN VERBOSE CREATE MATERIALIZED VIEW v AS SELECT 1",
                "CREATE",
            ),
            ("EXPLAIN REFRESH MATERIALIZED VIEW v", "REFRESH"),
            ("EXPLAIN EXECUTE p", "EXECUTE"),
            ("EXPLAIN (FORMAT json) EXECUTE p(1)", "EXECUTE"),
            ("EXPLAIN DECLARE c CURSOR FOR SELECT 1", "DECLARE"),
            ("EXPLAIN SHOW work_mem", "SHOW"),
            ("EXPLAIN (COSTS false", ""),
            ("EXPLAIN", ""),
        ] {
            let message = refused(sql);
            assert!(
                message.starts_with(
                    "EXPLAIN can only explain a statement starting with SELECT, WITH, VALUES, TABLE"
                ),
                "{sql}: {message}"
            );
            if keyword.is_empty() {
                assert!(!message.contains(", not"), "{sql}: {message}");
            } else {
                assert!(
                    message.ends_with(&format!("not {keyword}")),
                    "{sql}: {message}"
                );
            }
        }

        for sql in [
            "EXPLAIN SELECT 1",
            "EXPLAIN VERBOSE SELECT 1",
            "explain (costs false, format json) select 1",
            "EXPLAIN (FORMAT 'json') SELECT 1",
            "EXPLAIN WITH x AS (SELECT 1) SELECT * FROM x",
            "EXPLAIN VALUES (1)",
            "EXPLAIN TABLE t",
            "EXPLAIN (SELECT 1)",
            "EXPLAIN (VALUES (1))",
            "EXPLAIN ((SELECT 1))",
            "EXPLAIN (COSTS false) (SELECT 1) UNION (SELECT 2)",
            "EXPLAIN SELECT \"analyze\" FROM t",
        ] {
            assert_eq!(accepted(sql), sql, "{sql}");
        }
        assert_eq!(
            accepted("SELECT \"analyze\" FROM t"),
            "SELECT \"analyze\" FROM t"
        );
        assert_eq!(accepted("SELECT analyze FROM t"), "SELECT analyze FROM t");
    }

    #[test]
    fn unterminated_text_is_refused() {
        for (sql, what) in [
            ("SELECT 'abc", "quoted string"),
            ("SELECT E'abc\\'", "quoted string"),
            ("SELECT E'abc\\", "quoted string"),
            ("SELECT \"abc", "quoted identifier"),
            ("SELECT $$abc", "dollar-quoted string"),
            ("SELECT $t$abc$$", "dollar-quoted string"),
            ("SELECT 1 /* abc", "comment"),
            ("SELECT 1 /* a /* b */", "comment"),
        ] {
            let message = refused(sql);
            assert!(
                message.contains(&format!("unterminated {what}")),
                "{sql}: {message}"
            );
        }
    }

    #[test]
    fn sql_without_a_statement_is_a_query_error() {
        for sql in ["", "   ", "-- only a comment", "/* nothing */", ";", " ; ;"] {
            let result = check(sql);
            assert!(
                matches!(result, Err(Error::Query { ref message, .. }) if message == "the SQL holds no statement"),
                "{sql:?}: {result:?}"
            );
        }
    }

    #[test]
    fn a_lone_dollar_and_parameters_are_not_quotes() {
        assert_eq!(accepted("SELECT $1, $23 FROM t"), "SELECT $1, $23 FROM t");
        assert_eq!(accepted("SELECT 1 $ 2"), "SELECT 1 $ 2");
        assert_eq!(
            refused("SELECT $1; DELETE FROM t"),
            "only a single statement can run"
        );
        assert_eq!(
            refused("SELECT $x; DELETE FROM t"),
            "only a single statement can run"
        );
    }

    #[test]
    fn multi_byte_characters_are_identifier_bytes() {
        assert_eq!(accepted("SELECT 'é;' AS café"), "SELECT 'é;' AS café");
        assert_eq!(accepted("SELECT 1 AS 名前;"), "SELECT 1 AS 名前");
    }
}
