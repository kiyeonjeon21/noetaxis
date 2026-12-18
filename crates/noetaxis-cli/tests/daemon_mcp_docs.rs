//! docs/mcp/ checked against the tools the built `noetaxis mcp` declares,
//! with a real `noetaxisd` behind it ([ADR 0033]).
//!
//! The schemas come only from the server: each test starts a daemon, launches
//! `noetaxis mcp` and takes the tools from its own `tools/list`; no schema is
//! copied into this file.
//!
//! Every ```` ```json ```` block under docs/mcp/ follows a marker comment,
//! with only blank lines between them (docs/mcp/README.md, "How these
//! documents are checked"):
//!
//! - `<!-- schema: TOOL -->`: equal, as a JSON value, to the input schema the
//!   server declares for `TOOL`, and given once per tool;
//! - `<!-- example-call: TOOL -->`: `{"name": TOOL, "arguments": {...}}`,
//!   whose arguments validate against the declared schema of `TOOL`;
//! - `<!-- example-result: TOOL -->`: an object with a boolean `truncated`;
//! - `<!-- example-error -->`: `{"error":{"code","message"}}` and nothing
//!   else, as often as the documents show one;
//! - `<!-- example-config -->`: an `mcpServers` object whose servers run
//!   `noetaxis mcp` with flags the README documents.
//!
//! [`check`] fails for a declared tool with no schema or no example call or
//! result, for a block naming a tool the server does not declare, for a
//! schema that is not the declared one and for an example call whose
//! arguments do not validate, with the `jsonschema` validator; a non-vacuity
//! test feeds it diverging documents and expects each to be refused.
//! Two more tests run the documents against the server: every example call
//! answers a result with the fields of its documented result, the documented
//! correction proposal approved by a second client while it waits, and the
//! documented flags, error codes, refusals and JSON-RPC error match what the
//! server does.
//!
//! The sources are the committed fixtures, read in place: the core's SQLite
//! fixture as `shop` and the CSV files of fixtures/data as `activity`, the two
//! sources docs/mcp/tools.md describes. No PostgreSQL is needed.
//! The support module (tests/mcp_support/mod.rs) starts the daemon and the
//! client; see it for the skip rule without the sibling `noetaxisd`.
//!
//! [ADR 0033]: ../../../docs/decisions/0033-mcp-read-tools-and-output-bounds.md

mod mcp_support;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mcp_support::{
    DEADLINE, Daemon, Mcp, csv_dir, failure, mcp_output, noetaxis, noetaxisd, repository, scratch,
    sqlite_file, success,
};
use rmcp::model::Tool;
use rmcp::service::ServiceError;
use serde_json::{Map, Value, json};

/// The tests' name in a skip notice.
const SUITE: &str = "docs/mcp";

/// Their scratch group.
const GROUP: &str = "noetaxis-cli-daemon-mcp-docs";

/// The IDs docs/mcp/tools.md gives the sources `shop` and `activity`.
const DOC_SHOP: &str = "src_01jfz8v7c8d9e0f1g2h3j4k5m6";
const DOC_ACTIVITY: &str = "src_01jfz8v2b3c4d5e6f7g8h9j0k1";

/// The relationship docs/mcp/tools.md shows as approved.
const APPROVED: &str = "OrderItems.sku->Products.sku";

/// The ID docs/mcp/tools.md gives the artifact of its `execute_query`
/// example, which its `inspect_artifact` example reads.
const DOC_ARTIFACT: &str = "art_01jfz8m7r1n5c2h3k4p5q6r7sd";

/// What a marked block of docs/mcp/ is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Schema(String),
    Call(String),
    Result(String),
    Error,
    Config,
}

/// One marked JSON block of docs/mcp/.
#[derive(Debug, Clone)]
struct Block {
    /// The document and the line of its marker, for a problem's message.
    place: String,
    kind: Kind,
    value: Value,
}

/// The kind a marker comment names, or `None` when it names none.
fn marker(comment: &str) -> Option<Kind> {
    let inner = comment.strip_prefix("<!--")?.strip_suffix("-->")?.trim();
    let tool = |prefix: &str| {
        inner
            .strip_prefix(prefix)
            .map(|tool| tool.trim().to_owned())
            .filter(|tool| !tool.is_empty())
    };
    if let Some(tool) = tool("schema:") {
        Some(Kind::Schema(tool))
    } else if let Some(tool) = tool("example-call:") {
        Some(Kind::Call(tool))
    } else if let Some(tool) = tool("example-result:") {
        Some(Kind::Result(tool))
    } else {
        match inner {
            "example-error" => Some(Kind::Error),
            "example-config" => Some(Kind::Config),
            _ => None,
        }
    }
}

/// Every Markdown document of docs/mcp/, by name, with its text.
fn documents() -> Vec<(String, String)> {
    let dir = repository().join("docs/mcp");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    paths.sort();
    let documents: Vec<(String, String)> = paths
        .into_iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read_to_string(&path).unwrap())
        })
        .collect();
    let names: Vec<&str> = documents.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["README.md", "tools.md"]);
    documents
}

/// The text of the document `name` of `documents`.
fn document<'a>(documents: &'a [(String, String)], name: &str) -> &'a str {
    &documents.iter().find(|(found, _)| found == name).unwrap().1
}

/// The marked JSON blocks of `documents`, and a problem for every JSON block
/// without a marker, every marker without a block, every unknown marker and
/// every block that is not JSON.
fn blocks(documents: &[(String, String)]) -> (Vec<Block>, Vec<String>) {
    let mut blocks = Vec::new();
    let mut problems = Vec::new();
    for (name, text) in documents {
        let mut lines = text.lines().enumerate();
        let mut pending: Option<(Kind, String)> = None;
        while let Some((index, line)) = lines.next() {
            let place = format!("{name}:{}", index + 1);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(fence) = trimmed.strip_prefix("```") {
                let mut body = Vec::new();
                let mut closed = false;
                for (_, inner) in lines.by_ref() {
                    if inner.trim() == "```" {
                        closed = true;
                        break;
                    }
                    body.push(inner);
                }
                if !closed {
                    problems.push(format!("{place}: a code block that does not end"));
                }
                let marked = pending.take();
                if fence != "json" {
                    if let Some((_, at)) = marked {
                        problems.push(format!("{at}: the marker is followed by a {fence} block"));
                    }
                    continue;
                }
                let Some((kind, at)) = marked else {
                    problems.push(format!("{place}: a JSON block without a marker"));
                    continue;
                };
                match serde_json::from_str::<Value>(&body.join("\n")) {
                    Ok(value) => blocks.push(Block {
                        place: at,
                        kind,
                        value,
                    }),
                    Err(error) => problems.push(format!("{at}: not JSON: {error}")),
                }
                continue;
            }
            if let Some((_, at)) = pending.take() {
                problems.push(format!("{at}: the marker is not followed by a JSON block"));
            }
            if trimmed.starts_with("<!--") {
                match marker(trimmed) {
                    Some(kind) => pending = Some((kind, place)),
                    None => problems.push(format!("{place}: an unknown marker: {trimmed}")),
                }
            }
        }
        if let Some((_, at)) = pending {
            problems.push(format!("{at}: the marker is not followed by a JSON block"));
        }
    }
    (blocks, problems)
}

/// The long flags of a table row of the README's "Flags" table, such as
/// ``| `--workspace <WORKSPACE_ID>` | ... |``.
fn documented_flags(readme: &str) -> BTreeSet<String> {
    readme
        .lines()
        .filter_map(|line| line.strip_prefix("| `--"))
        .map(|rest| {
            let flag: String = rest
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                .collect();
            format!("--{flag}")
        })
        .collect()
}

/// Every input schema `tools` declares, by tool name.
fn declared(tools: &[Tool]) -> BTreeMap<String, Value> {
    tools
        .iter()
        .map(|tool| {
            (
                tool.name.to_string(),
                Value::Object(tool.input_schema.as_ref().clone()),
            )
        })
        .collect()
}

/// Every problem of `blocks` against the tools `tools` declares, with the
/// flags `flags` the README documents; none when the documents are right.
fn check(blocks: &[Block], tools: &[Tool], flags: &BTreeSet<String>) -> Vec<String> {
    let declared = declared(tools);
    let mut problems = Vec::new();
    let mut schemas: BTreeMap<&str, usize> = BTreeMap::new();
    let mut calls: BTreeMap<&str, usize> = BTreeMap::new();
    let mut results: BTreeMap<&str, usize> = BTreeMap::new();
    for Block { place, kind, value } in blocks {
        let tool_of = |tool: &str, what: &str| {
            declared.get(tool).ok_or_else(|| {
                format!("{place}: the {what} names {tool}, a tool the server does not declare")
            })
        };
        match kind {
            Kind::Schema(tool) => match tool_of(tool, "schema") {
                Err(problem) => problems.push(problem),
                Ok(schema) => {
                    *schemas.entry(tool.as_str()).or_default() += 1;
                    if schema != value {
                        problems.push(format!(
                            "{place}: the documented schema of {tool} is not the declared one: \
                             documented {value}, declared {schema}"
                        ));
                    }
                }
            },
            Kind::Call(tool) => match tool_of(tool, "example call") {
                Err(problem) => problems.push(problem),
                Ok(schema) => {
                    *calls.entry(tool.as_str()).or_default() += 1;
                    problems.extend(
                        check_call(tool, schema, value)
                            .err()
                            .map(|problem| format!("{place}: {problem}")),
                    );
                }
            },
            Kind::Result(tool) => match tool_of(tool, "example result") {
                Err(problem) => problems.push(problem),
                Ok(_) => {
                    *results.entry(tool.as_str()).or_default() += 1;
                    if !value.get("truncated").is_some_and(Value::is_boolean) {
                        problems.push(format!(
                            "{place}: the example result of {tool} has no boolean truncated"
                        ));
                    }
                }
            },
            Kind::Error => problems.extend(
                check_error(value)
                    .err()
                    .map(|problem| format!("{place}: {problem}")),
            ),
            Kind::Config => problems.extend(
                check_config(value, flags)
                    .err()
                    .map(|problem| format!("{place}: {problem}")),
            ),
        }
    }
    for tool in declared.keys() {
        let tool = tool.as_str();
        match schemas.get(tool).copied().unwrap_or(0) {
            1 => {}
            0 => problems.push(format!("{tool} has no documented schema")),
            many => problems.push(format!("{tool} has {many} documented schemas")),
        }
        if !calls.contains_key(tool) {
            problems.push(format!("{tool} has no example call"));
        }
        if !results.contains_key(tool) {
            problems.push(format!("{tool} has no example result"));
        }
    }
    let kinds = |wanted: &Kind| blocks.iter().filter(|block| block.kind == *wanted).count();
    if kinds(&Kind::Error) == 0 {
        problems.push("no example of the error shape".to_owned());
    }
    if kinds(&Kind::Config) == 0 {
        problems.push("no example of an agent's configuration".to_owned());
    }
    problems
}

/// Whether the example call `call` of `tool` names it and has arguments that
/// validate against its declared input schema `schema`.
fn check_call(tool: &str, schema: &Value, call: &Value) -> Result<(), String> {
    let Some(object) = call.as_object() else {
        return Err(format!("the example call of {tool} is not an object"));
    };
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    if keys != ["arguments", "name"] {
        return Err(format!(
            "the example call of {tool} has the fields {keys:?}, not name and arguments"
        ));
    }
    if object["name"] != tool {
        return Err(format!(
            "the example call marked {tool} names {}",
            object["name"]
        ));
    }
    let validator = jsonschema::validator_for(schema)
        .map_err(|error| format!("the declared schema of {tool} is not a schema: {error}"))?;
    validator.validate(&object["arguments"]).map_err(|error| {
        format!(
            "the arguments of the example call of {tool} do not validate against its declared \
             schema: {error}: {}",
            object["arguments"]
        )
    })
}

/// Whether `error` is the one error shape, `{"error":{"code","message"}}`
/// with two strings that are not empty.
fn check_error(error: &Value) -> Result<(), String> {
    let shaped = error.as_object().is_some_and(|outer| {
        outer.len() == 1
            && outer
                .get("error")
                .and_then(Value::as_object)
                .is_some_and(|inner| {
                    inner.len() == 2
                        && ["code", "message"].iter().all(|field| {
                            inner
                                .get(*field)
                                .and_then(Value::as_str)
                                .is_some_and(|text| !text.is_empty())
                        })
                })
    });
    if shaped {
        Ok(())
    } else {
        Err(format!("the example error is not the error shape: {error}"))
    }
}

/// Whether `config` is an `mcpServers` object whose every server runs
/// `noetaxis mcp` with long flags of `flags` only.
fn check_config(config: &Value, flags: &BTreeSet<String>) -> Result<(), String> {
    let servers = config
        .get("mcpServers")
        .and_then(Value::as_object)
        .filter(|servers| !servers.is_empty())
        .ok_or_else(|| format!("the example configuration has no mcpServers: {config}"))?;
    for (name, server) in servers {
        let command = server.get("command").and_then(Value::as_str);
        let args: Option<Vec<&str>> = server
            .get("args")
            .and_then(Value::as_array)
            .and_then(|args| args.iter().map(Value::as_str).collect());
        let (Some(command), Some(args)) = (command, args) else {
            return Err(format!(
                "the server {name} has no command or no string args"
            ));
        };
        if !command.ends_with("noetaxis") || args.first() != Some(&"mcp") {
            return Err(format!("the server {name} does not run noetaxis mcp"));
        }
        if let Some(flag) = args
            .iter()
            .find(|arg| arg.starts_with("--") && !flags.contains(**arg))
        {
            return Err(format!(
                "the server {name} passes {flag}, which the README's flags do not document"
            ));
        }
    }
    Ok(())
}

/// One running daemon with the workspace `sales` and its open session.
struct Fixture {
    daemon: Daemon,
    workspace_id: String,
    session_id: String,
    // Dropped last, so the daemon stops before its directory goes.
    dir: mcp_support::Scratch,
}

impl Fixture {
    /// The fixture of `test`, or `None` when the tests skip.
    fn start(test: &str) -> Option<Self> {
        let binary = noetaxisd(SUITE)?;
        let dir = scratch(GROUP, test);
        let daemon = Daemon::start(&binary, &dir.join("state"), &[]);
        let (workspace_id, session_id) = daemon.workspace("sales");
        Some(Self {
            daemon,
            workspace_id,
            session_id,
            dir,
        })
    }

    /// A server bound to `sales`, as a local client.
    fn mcp(&self) -> Mcp {
        Mcp::start(&self.daemon.mcp_args(&self.workspace_id, &self.session_id))
    }

    /// The tools a server bound to `sales` declares, from its `tools/list`.
    fn tools(&self) -> Vec<Tool> {
        let mcp = self.mcp();
        let tools = mcp.tools();
        assert_eq!(mcp.close().code(), Some(0));
        tools
    }
}

#[test]
fn docs_mcp_documents_every_declared_tool_with_its_exact_schema_and_a_valid_example() {
    let Some(fixture) = Fixture::start("documented") else {
        return;
    };
    let tools = fixture.tools();
    assert!(!tools.is_empty());
    let documents = documents();
    let (blocks, problems) = blocks(&documents);
    assert_eq!(problems, Vec::<String>::new());
    let flags = documented_flags(document(&documents, "README.md"));
    let problems = check(&blocks, &tools, &flags);
    assert!(
        problems.is_empty(),
        "docs/mcp/ does not match the server's tools:\n{}",
        problems.join("\n")
    );
    // Every declared tool was checked: one schema and at least one example
    // call each, and every example call validated.
    let count =
        |wanted: fn(&Kind) -> bool| blocks.iter().filter(|block| wanted(&block.kind)).count();
    assert_eq!(count(|kind| matches!(kind, Kind::Schema(_))), tools.len());
    assert!(count(|kind| matches!(kind, Kind::Call(_))) >= tools.len());
}

#[test]
fn the_check_refuses_diverging_missing_and_undeclared_documentation() {
    let Some(fixture) = Fixture::start("non-vacuity") else {
        return;
    };
    let tools = fixture.tools();
    let documents = documents();
    let flags = documented_flags(document(&documents, "README.md"));
    let (original, problems) = blocks(&documents);
    assert_eq!(problems, Vec::<String>::new());
    assert_eq!(check(&original, &tools, &flags), Vec::<String>::new());

    /// The problems of `original` changed by `change`, which must find what
    /// it changes.
    fn refused(
        original: &[Block],
        tools: &[Tool],
        flags: &BTreeSet<String>,
        change: impl FnOnce(&mut Vec<Block>),
    ) -> String {
        let mut changed = original.to_vec();
        change(&mut changed);
        let problems = check(&changed, tools, flags);
        assert!(!problems.is_empty(), "the change was not refused");
        problems.join("\n")
    }
    fn block<'a>(blocks: &'a mut [Block], wanted: &Kind) -> &'a mut Value {
        &mut blocks
            .iter_mut()
            .find(|block| block.kind == *wanted)
            .unwrap_or_else(|| panic!("no block {wanted:?}"))
            .value
    }
    fn rename(object: &mut Value, from: &str, to: &str) {
        let object = object.as_object_mut().unwrap();
        let value = object.remove(from).unwrap_or_else(|| panic!("no {from}"));
        object.insert(to.to_owned(), value);
    }
    let call = |tool: &str| Kind::Call(tool.to_owned());
    let schema = |tool: &str| Kind::Schema(tool.to_owned());

    // An example whose property name diverges from the schema.
    let problems = refused(&original, &tools, &flags, |blocks| {
        rename(
            &mut block(blocks, &call("describe_table"))["arguments"],
            "table",
            "tabel",
        );
    });
    assert!(
        problems.contains("example call of describe_table do not validate"),
        "{problems}"
    );
    // An example whose argument has the wrong type, and one out of range.
    let problems = refused(&original, &tools, &flags, |blocks| {
        block(blocks, &call("resolve_term"))["arguments"]["limit"] = json!("3");
    });
    assert!(
        problems.contains("resolve_term do not validate"),
        "{problems}"
    );
    let problems = refused(&original, &tools, &flags, |blocks| {
        block(blocks, &call("validate_sql"))["arguments"]["statements"] = json!([]);
    });
    assert!(
        problems.contains("validate_sql do not validate"),
        "{problems}"
    );
    // An example call marked for one tool that names another.
    let problems = refused(&original, &tools, &flags, |blocks| {
        block(blocks, &call("list_metrics"))["name"] = json!("list_sources");
    });
    assert!(problems.contains("marked list_metrics names"), "{problems}");

    // A schema whose property name diverges, and one whose description does.
    let problems = refused(&original, &tools, &flags, |blocks| {
        rename(
            &mut block(blocks, &schema("describe_table"))["properties"],
            "table",
            "tabel",
        );
    });
    assert!(
        problems.contains("schema of describe_table is not the declared one"),
        "{problems}"
    );
    let problems = refused(&original, &tools, &flags, |blocks| {
        block(blocks, &schema("list_relationships"))["properties"]["table"]["description"] =
            json!("Another description.");
    });
    assert!(
        problems.contains("schema of list_relationships is not the declared one"),
        "{problems}"
    );

    // A declared tool without a schema, without an example call, and with two
    // schemas.
    let problems = refused(&original, &tools, &flags, |blocks| {
        blocks.retain(|block| block.kind != schema("list_metrics"));
    });
    assert!(
        problems.contains("list_metrics has no documented schema"),
        "{problems}"
    );
    let problems = refused(&original, &tools, &flags, |blocks| {
        blocks.retain(|block| block.kind != call("list_metrics"));
    });
    assert!(
        problems.contains("list_metrics has no example call"),
        "{problems}"
    );
    let problems = refused(&original, &tools, &flags, |blocks| {
        let twice = blocks
            .iter()
            .find(|block| block.kind == schema("list_sources"))
            .unwrap()
            .clone();
        blocks.push(twice);
    });
    assert!(
        problems.contains("list_sources has 2 documented schemas"),
        "{problems}"
    );

    // An example, a schema and a result naming a tool the server does not
    // declare.
    for kind in [
        call("drop_table"),
        schema("drop_table"),
        Kind::Result("drop_table".to_owned()),
    ] {
        let problems = refused(&original, &tools, &flags, |blocks| {
            blocks.push(Block {
                place: "added".to_owned(),
                kind,
                value: json!({"name": "drop_table", "arguments": {}, "truncated": false}),
            });
        });
        assert!(
            problems.contains("names drop_table, a tool the server does not declare"),
            "{problems}"
        );
    }

    // A result without truncated, an error of another shape, and a
    // configuration with an undocumented flag.
    let problems = refused(&original, &tools, &flags, |blocks| {
        let result = block(blocks, &Kind::Result("describe_schema".to_owned()));
        result.as_object_mut().unwrap().remove("truncated");
    });
    assert!(problems.contains("has no boolean truncated"), "{problems}");
    let problems = refused(&original, &tools, &flags, |blocks| {
        block(blocks, &Kind::Error)["error"]["detail"] = json!("more");
    });
    assert!(problems.contains("not the error shape"), "{problems}");
    let problems = refused(&original, &tools, &flags, |blocks| {
        let config = block(blocks, &Kind::Config);
        let server = config["mcpServers"].as_object_mut().unwrap();
        let (_, server) = server.iter_mut().next().unwrap();
        server["args"]
            .as_array_mut()
            .unwrap()
            .push(json!("--max-rows"));
    });
    assert!(problems.contains("passes --max-rows"), "{problems}");

    // The documents' own form: a JSON block without a marker, a marker
    // without a block, and an unknown marker.
    let text = "# T\n\n```json\n{}\n```\n\n<!-- schema: list_sources -->\nprose\n\n\
                <!-- example: list_sources -->\n```json\n{}\n```\n";
    let (_, problems) = blocks(&[("bad.md".to_owned(), text.to_owned())]);
    assert_eq!(
        problems,
        [
            "bad.md:3: a JSON block without a marker",
            "bad.md:7: the marker is not followed by a JSON block",
            "bad.md:10: an unknown marker: <!-- example: list_sources -->",
            "bad.md:11: a JSON block without a marker",
        ]
    );
}

/// The arguments of the documented example call `call`, with the documented
/// source and artifact IDs replaced by those of the fixture.
fn arguments(call: &Value, ids: &[(&str, &str)]) -> Value {
    let mut arguments = call["arguments"].clone();
    for field in ["source_id", "artifact_id"] {
        if let Some(id) = arguments.get_mut(field) {
            let documented = id.as_str().unwrap().to_owned();
            let (_, real) = ids
                .iter()
                .find(|(doc, _)| *doc == documented)
                .unwrap_or_else(|| panic!("{documented} is not an ID of docs/mcp/tools.md"));
            *id = json!(real);
        }
    }
    arguments
}

/// A second client that approves the first pending approval of the
/// workspace `workspace_id` of the daemon on `state_dir` as soon as it is
/// listed, as a person would while the documented proposal waits; its
/// thread answers the approval's ID.
fn approve_when_pending(state_dir: PathBuf, workspace_id: String) -> JoinHandle<String> {
    thread::spawn(move || {
        let client = |args: &[&str]| {
            let output = Command::new(noetaxis())
                .arg("daemon")
                .arg("--state-dir")
                .arg(&state_dir)
                .args(args)
                .env_remove("NOETAXIS_STATE_DIR")
                .env_remove("NOETAXIS_DEVICE")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let start = Instant::now();
        let approval_id = loop {
            let listed = client(&["approval", "list", &workspace_id, "--pending"]);
            if let Some(id) = listed
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("approval "))
                .and_then(|rest| rest.split(' ').next())
            {
                break id.to_owned();
            }
            assert!(
                start.elapsed() < DEADLINE,
                "no pending approval within {DEADLINE:?}"
            );
            thread::sleep(Duration::from_millis(20));
        };
        client(&["approval", "approve", &approval_id]);
        approval_id
    })
}

/// The names of the fields of `object`.
fn keys(object: &Map<String, Value>) -> BTreeSet<&str> {
    object.keys().map(String::as_str).collect()
}

#[test]
fn every_example_call_answers_a_result_with_the_documented_fields() {
    let Some(fixture) = Fixture::start("examples") else {
        return;
    };
    let daemon = &fixture.daemon;
    let shop = daemon.register(&fixture.workspace_id, "shop", "sqlite", &sqlite_file());
    daemon.discover(&shop);
    let activity = daemon.register(&fixture.workspace_id, "activity", "csv", &csv_dir());
    daemon.discover(&activity);
    // The approved item the knowledge example shows, through the CLI's
    // approval path on the daemon's graph file.
    let accepted = Command::new(noetaxis())
        .args(["graph", "accept", APPROVED, "--graph"])
        .arg(daemon.graph(&shop))
        .output()
        .unwrap();
    assert_eq!(accepted.status.code(), Some(0), "{accepted:?}");
    let mut ids = vec![(DOC_SHOP, shop.clone()), (DOC_ACTIVITY, activity.clone())];

    let (blocks, problems) = blocks(&documents());
    assert_eq!(problems, Vec::<String>::new());
    let mcp = fixture.mcp();
    let mut answered = BTreeSet::new();
    let mut last_call: Option<(&str, Value)> = None;
    for block in &blocks {
        match &block.kind {
            Kind::Call(tool) => {
                let pairs: Vec<(&str, &str)> = ids
                    .iter()
                    .map(|(doc, real)| (*doc, real.as_str()))
                    .collect();
                // The documented proposal waits for a person, whom a second
                // client plays.
                let person = (tool == "propose_semantic_correction").then(|| {
                    approve_when_pending(daemon.state_dir.clone(), fixture.workspace_id.clone())
                });
                let answer = success(&mcp.call(tool, arguments(&block.value, &pairs)));
                if let Some(person) = person {
                    let approval_id = person.join().unwrap();
                    assert_eq!(answer["approval_id"], approval_id.as_str());
                    assert_eq!(answer["outcome"], "approved");
                }
                // The artifact the documented query created is the one the
                // documented page reads.
                if tool == "execute_query" {
                    let artifact = answer["artifact_id"].as_str().unwrap().to_owned();
                    ids.push((DOC_ARTIFACT, artifact));
                }
                last_call = Some((tool.as_str(), answer));
            }
            Kind::Result(tool) => {
                let Some((called, answer)) = &last_call else {
                    panic!("{}: an example result before any example call", block.place);
                };
                assert_eq!(
                    *called,
                    tool.as_str(),
                    "{}: the result follows another tool's call",
                    block.place
                );
                let documented = block.value.as_object().unwrap();
                let real = answer.as_object().unwrap();
                assert_eq!(keys(documented), keys(real), "{}", block.place);
                // The array of items: each documented item has the fields of
                // an item of the real answer.
                for (field, value) in documented {
                    assert_eq!(
                        value.is_array(),
                        real[field].is_array(),
                        "{}: {field}",
                        block.place
                    );
                    let (Some(items), Some(real_items)) =
                        (value.as_array(), real[field].as_array())
                    else {
                        continue;
                    };
                    let real_keys: Vec<BTreeSet<&str>> = real_items
                        .iter()
                        .filter_map(Value::as_object)
                        .map(keys)
                        .collect();
                    for item in items.iter().filter_map(Value::as_object) {
                        assert!(
                            real_keys.contains(&keys(item)),
                            "{}: a documented item of {field} has the fields {:?}, no real one \
                             does: {real_items:?}",
                            block.place,
                            keys(item)
                        );
                    }
                }
                // Each documented status of the knowledge is in the real one.
                if tool == "get_verified_knowledge" {
                    let statuses = |items: &Value| -> BTreeSet<String> {
                        items
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|item| item["status"].as_str().unwrap().to_owned())
                            .collect()
                    };
                    assert_eq!(statuses(&documented["items"]), statuses(&real["items"]));
                }
                answered.insert(tool.clone());
            }
            Kind::Schema(_) | Kind::Error | Kind::Config => {}
        }
    }
    let declared: BTreeSet<String> = mcp
        .tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(answered, declared);
    assert_eq!(mcp.close().code(), Some(0));
}

#[test]
fn the_documented_flags_error_codes_and_json_rpc_errors_are_the_servers() {
    let Some(mut fixture) = Fixture::start("readme") else {
        return;
    };
    let documents = documents();
    let readme = document(&documents, "README.md");
    let flags = documented_flags(readme);

    // The README's flags are the flags of `noetaxis mcp --help`, but --help.
    let help = mcp_output(&[OsString::from("--help")]);
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    let help = String::from_utf8(help.stdout).unwrap();
    // An option's line starts with its flags, indented less than its
    // description.
    let offered: BTreeSet<String> = help
        .lines()
        .filter_map(|line| {
            line.strip_prefix("      --")
                .or_else(|| line.strip_prefix("  -h, --"))
        })
        .map(|rest| format!("--{}", rest.split(' ').next().unwrap()))
        .filter(|flag| flag != "--help")
        .collect();
    assert_eq!(flags, offered);

    // A local client launched with --address and --token-file, as the README
    // describes, introduces itself as noetaxis with the tools capability.
    let daemon = &fixture.daemon;
    let address = daemon
        .readiness
        .split(' ')
        .find_map(|field| field.strip_prefix("listen="))
        .unwrap()
        .to_owned();
    let token_file = fixture.dir.join("token");
    fs::write(&token_file, daemon.token()).unwrap();
    let mcp = Mcp::start(&[
        OsString::from("--address"),
        OsString::from(&address),
        OsString::from("--token-file"),
        token_file.into_os_string(),
        OsString::from("--workspace"),
        OsString::from(&fixture.workspace_id),
        OsString::from("--session"),
        OsString::from(&fixture.session_id),
    ]);
    let (name, _, tools_capability, _) = mcp.server();
    assert_eq!(name, "noetaxis");
    assert!(tools_capability);
    assert!(readme.contains("as `noetaxis`"));

    // Each failure is the documented shape with a documented code.
    let shop = daemon.register(&fixture.workspace_id, "shop", "sqlite", &sqlite_file());
    daemon.discover(&shop);
    let documented_code = |code: &str| {
        assert!(
            readme.contains(&format!("| `{code}` |")),
            "{code} is not in the README's codes"
        );
    };
    let query = |statement: &str, key: &str| json!({"source_id": shop, "statement": statement, "idempotency_key": key});
    for (tool, arguments, expected) in [
        (
            "describe_schema",
            json!({"source_id": "src_01jfz8m7r1n5c2h3k4p5q6r7sb"}),
            "unknown_source",
        ),
        (
            "describe_table",
            json!({"source_id": shop, "table": "Nope"}),
            "unknown_table",
        ),
        (
            "describe_table",
            json!({"source_id": shop}),
            "invalid_arguments",
        ),
        (
            "inspect_artifact",
            json!({"artifact_id": DOC_ARTIFACT}),
            "unknown_artifact",
        ),
        (
            "execute_query",
            query("DELETE FROM Orders", "write"),
            "read_only",
        ),
        (
            "execute_query",
            query("SELECT FROM WHERE", "broken"),
            "query_failed",
        ),
        (
            "execute_query",
            query("SELECT 2", "write"),
            "idempotency_key_reused",
        ),
        (
            "propose_semantic_correction",
            json!({
                "source_id": shop,
                "relationship_key": "Nope.id->Orders.id",
                "verdict": "accepted",
                "idempotency_key": "nope",
            }),
            "unknown_relationship",
        ),
    ] {
        let (code, _) = failure(&mcp.call(tool, arguments));
        assert_eq!(code, expected);
        documented_code(&code);
    }

    // The documented policy defaults are those `noetaxisd workspace policy
    // show` prints, and a denial is the documented error.
    let policy = |args: &[&str]| {
        let mut command = vec!["workspace", "policy"];
        command.extend(args);
        command.push(&fixture.workspace_id);
        let output = daemon.admin(&command);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let shown = policy(&["show"]);
    for (field, documented) in [
        ("max_rows=10000", "| rows | 10000 |"),
        ("max_result_bytes=16777216", "| bytes | 16777216 |"),
        (
            "statement_timeout_ms=30000",
            "| statement timeout | 30000 ms |",
        ),
        (
            "sources=all",
            "| allowed sources | every source of the workspace |",
        ),
    ] {
        assert!(shown.contains(field), "{shown}");
        assert!(readme.contains(documented), "{documented}");
    }
    let activity = daemon.register(&fixture.workspace_id, "activity", "csv", &csv_dir());
    policy(&["set", "--allow-source", &activity]);
    // The documented policy denial and refused proposal are real ones.
    let documented_message = |code: &str| {
        let documented = blocks(&documents)
            .0
            .into_iter()
            .find(|block| block.kind == Kind::Error && block.value["error"]["code"] == code)
            .unwrap_or_else(|| panic!("no documented {code}"));
        documented.value["error"]["message"]
            .as_str()
            .unwrap()
            .replace("ws_01jfz8m7r1n5c2h3k4p5q6r7s8", &fixture.workspace_id)
            .replace(DOC_SHOP, &shop)
    };
    let (code, message) = failure(&mcp.call("execute_query", query("SELECT 1", "denied")));
    assert_eq!(code, "policy_denied");
    documented_code(&code);
    assert_eq!(message, documented_message(&code));
    let (code, message) = failure(&mcp.call(
        "propose_semantic_correction",
        json!({
            "source_id": shop,
            "relationship_key": "Nope.id->Orders.id",
            "verdict": "accepted",
            "idempotency_key": "documented",
        }),
    ));
    assert_eq!(code, "unknown_relationship");
    assert_eq!(message, documented_message(&code));

    // A tool the server does not declare is the documented JSON-RPC error.
    match mcp.call_raw("drop_table", json!({})) {
        Err(ServiceError::McpError(error)) => {
            assert_eq!(error.code.0, -32602);
            assert!(readme.contains(&format!("`{}`", error.code.0)));
        }
        other => panic!("expected a JSON-RPC error: {other:?}"),
    }

    // A daemon that stopped is the documented daemon_unreachable.
    fixture.daemon.stop();
    let (code, _) = failure(&mcp.call("list_sources", json!({})));
    assert_eq!(code, "daemon_unreachable");
    documented_code(&code);

    // stdout carried only MCP messages, nothing went to stderr, and the
    // server exits with status 0 when stdin closes, as documented.
    for line in mcp.stdout().lines() {
        let message: Value = serde_json::from_str(line).unwrap();
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
    assert_eq!(mcp.stderr(), "");
    assert_eq!(mcp.close().code(), Some(0));
}
