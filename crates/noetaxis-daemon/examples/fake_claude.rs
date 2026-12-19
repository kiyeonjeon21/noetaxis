//! A stand-in for Claude Code in the daemon's tests: `noetaxisd` runs it as
//! its Claude Code executable, and it replays the lines a test wrote for it
//! and records how it was started.
//!
//! It is an example of `noetaxis-daemon`, built by `cargo test` and never
//! installed, and it uses only the standard library and `serde_json`.
//! The daemon gives Claude Code an environment of a fixed allowlist, so a
//! test cannot reach it through a variable: everything goes through files
//! beside the path it is started as, its `argv[0]`, which a test makes a
//! symbolic link to the built example in a directory of its own:
//!
//! - `<PATH>.scenario`, which the test writes, is a JSON object with a
//!   `turns` array; the n-th start plays the n-th turn, and a start past the
//!   last turn plays the last one.
//!   A start's number is the position of its line in `<PATH>.invocations`,
//!   so starts are counted in the order they recorded themselves, which is
//!   not always the order the daemon started them in: a test that needs a
//!   turn played by a given block waits for the block before it to show its
//!   start (its session recorded, say) before it starts the next.
//! - `<PATH>.invocations` gets one JSON line per start, appended before
//!   anything else is done: `args` (the arguments after `argv[0]`), `env`
//!   (the whole environment, as an object), `cwd`, `pid` (its own process
//!   ID), and, when the arguments
//!   name one with `--mcp-config`, `mcp_config_path`, `mcp_config_mode` (its
//!   mode bits) and `mcp_config` (its content as JSON, or null when it cannot
//!   be read as JSON).
//! - `<PATH>.stdin` gets one JSON line per line read on standard input:
//!   `invocation` (the 1-based number of the start) and `line`.
//! - `<PATH>.mcp` gets one JSON line per MCP tool call of a `permission` or
//!   `mcp_call` step: `invocation`, `tool`, `arguments` and `response`, the
//!   JSON-RPC `result` or `error` of the call, and for a `permission` step
//!   also `answer`, the JSON its text content holds, or null when the
//!   result is not what Claude Code 2.1.353 takes from a permission prompt
//!   tool: one text block and no structured content.
//! - `<PATH>.mcp-stderr` gets the standard error of the MCP servers it
//!   starts.
//!
//! A turn is a JSON object:
//!
//! - `read_stdin` (default true): read standard input to its end before
//!   the steps, recording each line;
//! - `steps`: an array of objects, each with one of `emit` (a JSON value,
//!   written as one line), `raw` (a text, written as one line as it is),
//!   `long_line` (a number of `x` bytes, written as one line), `sleep_ms`,
//!   `stderr` (a text, written as one line on standard error), `hang`
//!   (true: write a line of an unknown type every 100 ms until standard
//!   output is closed, so the process ends once its reader is gone) or
//!   `wait` (a name: the same as `hang` until the file `<PATH>.<name>`
//!   exists, which a test creates to tell the turn to go on, then the next
//!   step), `permission` (an object with `tool_name`, `input` and
//!   `tool_use_id`: the call of the permission prompt tool, see below) or
//!   `mcp_call` (an object with `name` and `arguments`: a call of that tool
//!   of the same MCP server);
//! - `exit_code` (default 0): the status it exits with.
//!
//! The MCP client mode plays what Claude Code does with the MCP server of
//! its `--mcp-config` file: at the first `permission` or `mcp_call` step of
//! a start, it launches the server the value of `--permission-prompt-tool`
//! names, `mcp__<SERVER>__<TOOL>`, from the `command` and `args` the file
//! gives it, with its own environment, and speaks newline-delimited
//! JSON-RPC to it on the server's standard input and output: `initialize`,
//! `notifications/initialized`, then one `tools/call` per step, each waited
//! for, the notifications the server sends being skipped.
//! A `permission` step calls `<TOOL>` with the step's object as its
//! arguments, as Claude Code calls its permission prompt tool.
//! The server's standard input is closed, and the server waited for, once
//! the steps are played.
//! A start whose arguments name no such server, or whose server cannot be
//! started or answers no JSON-RPC, ends with status 5.
//!
//! A write to standard output that fails, as when the daemon is gone, ends
//! the process with status 0.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{self, Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};

fn main() -> ExitCode {
    let args: Vec<String> = env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let Some(program) = args.first().map(PathBuf::from) else {
        return ExitCode::from(2);
    };
    let file = |suffix: &str| {
        let mut name = program.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };

    let invocation = match record_start(&file(".invocations"), &args[1..]) {
        Ok(invocation) => invocation,
        Err(error) => {
            eprintln!("fake_claude: cannot record the start: {error}");
            return ExitCode::from(3);
        }
    };
    let scenario: Value = match fs::read_to_string(file(".scenario"))
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
    {
        Ok(scenario) => scenario,
        Err(error) => {
            eprintln!("fake_claude: cannot read the scenario: {error}");
            return ExitCode::from(4);
        }
    };
    let turns = scenario["turns"].as_array().cloned().unwrap_or_default();
    let Some(turn) = turns
        .get(
            invocation
                .saturating_sub(1)
                .min(turns.len().saturating_sub(1)),
        )
        .cloned()
    else {
        eprintln!("fake_claude: the scenario has no turn");
        return ExitCode::from(4);
    };

    if turn["read_stdin"].as_bool().unwrap_or(true) {
        let stdin_file = file(".stdin");
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let record = json!({"invocation": invocation, "line": line});
            if append(&stdin_file, &record).is_err() {
                return ExitCode::from(3);
            }
        }
    }

    let mut player = Player {
        invocation,
        args: &args[1..],
        file: &file,
        mcp: None,
    };
    let mut played = Ok(());
    for step in turn["steps"].as_array().cloned().unwrap_or_default() {
        played = player.play(&step);
        if played.is_err() {
            break;
        }
    }
    if let Some(mcp) = player.mcp.take() {
        mcp.close();
    }
    match played {
        Ok(()) => {
            let code = turn["exit_code"].as_u64().unwrap_or(0);
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Err(Stop::OutputClosed) => ExitCode::SUCCESS,
        Err(Stop::Mcp(error)) => {
            eprintln!("fake_claude: {error}");
            ExitCode::from(5)
        }
    }
}

/// Why the steps stopped before their end.
enum Stop {
    /// A write to standard output failed.
    OutputClosed,
    /// The MCP server could not be reached.
    Mcp(String),
}

impl From<io::Error> for Stop {
    fn from(_: io::Error) -> Self {
        Self::OutputClosed
    }
}

/// What plays the steps of one start.
struct Player<'a, F: Fn(&str) -> PathBuf> {
    /// The 1-based number of the start.
    invocation: usize,
    /// The arguments after `argv[0]`.
    args: &'a [String],
    /// The files beside the fake, by their suffix.
    file: &'a F,
    /// The MCP server, once a step started it.
    mcp: Option<McpClient>,
}

impl<F: Fn(&str) -> PathBuf> Player<'_, F> {
    /// Plays one step.
    fn play(&mut self, step: &Value) -> Result<(), Stop> {
        if let Some(arguments) = step.get("permission") {
            let (_, tool) = self.permission_tool()?;
            let response = self.mcp()?.call(&tool, arguments)?;
            let answer = permission_answer(&response["result"]).unwrap_or(Value::Null);
            return self.record(&tool, arguments, &response, Some(answer));
        }
        if let Some(call) = step.get("mcp_call") {
            let tool = call["name"].as_str().unwrap_or_default().to_owned();
            let response = self.mcp()?.call(&tool, &call["arguments"])?;
            return self.record(&tool, &call["arguments"], &response, None);
        }
        Ok(play(step, self.file)?)
    }

    /// The server and the tool `--permission-prompt-tool` names.
    fn permission_tool(&self) -> Result<(String, String), Stop> {
        let named = self
            .args
            .iter()
            .position(|arg| arg == "--permission-prompt-tool")
            .and_then(|index| self.args.get(index + 1))
            .ok_or_else(|| Stop::Mcp("no --permission-prompt-tool argument".to_owned()))?;
        named
            .strip_prefix("mcp__")
            .and_then(|rest| rest.split_once("__"))
            .map(|(server, tool)| (server.to_owned(), tool.to_owned()))
            .ok_or_else(|| Stop::Mcp(format!("{named} names no tool of an MCP server")))
    }

    /// The MCP server of the start, launched and initialized the first time.
    fn mcp(&mut self) -> Result<&mut McpClient, Stop> {
        if self.mcp.is_none() {
            let (server, _) = self.permission_tool()?;
            let config = self
                .args
                .iter()
                .position(|arg| arg == "--mcp-config")
                .and_then(|index| self.args.get(index + 1))
                .ok_or_else(|| Stop::Mcp("no --mcp-config argument".to_owned()))?;
            let document: Value = fs::read_to_string(config)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .ok_or_else(|| Stop::Mcp(format!("cannot read the MCP configuration {config}")))?;
            let named = &document["mcpServers"][&server];
            let stderr = OpenOptions::new()
                .create(true)
                .append(true)
                .open((self.file)(".mcp-stderr"))
                .map_err(|error| Stop::Mcp(format!("cannot open the MCP stderr file: {error}")))?;
            self.mcp = Some(McpClient::start(named, stderr)?);
        }
        self.mcp
            .as_mut()
            .ok_or_else(|| Stop::Mcp("the MCP server did not start".to_owned()))
    }

    /// Records one tool call in `<PATH>.mcp`.
    fn record(
        &self,
        tool: &str,
        arguments: &Value,
        response: &Value,
        answer: Option<Value>,
    ) -> Result<(), Stop> {
        let mut record = json!({
            "invocation": self.invocation,
            "tool": tool,
            "arguments": arguments,
            "response": response.get("result").or_else(|| response.get("error")),
        });
        if let Some(answer) = answer {
            record["answer"] = answer;
        }
        append(&(self.file)(".mcp"), &record)
            .map_err(|error| Stop::Mcp(format!("cannot record the MCP call: {error}")))
    }
}

/// A stdio MCP server the fake launched, as Claude Code launches the
/// servers of its MCP configuration.
struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    /// The ID of the next request.
    next_id: u64,
}

impl McpClient {
    /// Launches the server `server`, an entry of `mcpServers`, with its
    /// standard error to `stderr`, and initializes it.
    fn start(server: &Value, stderr: fs::File) -> Result<Self, Stop> {
        let command = server["command"]
            .as_str()
            .ok_or_else(|| Stop::Mcp(format!("the MCP server {server} has no command")))?;
        let args: Vec<&str> = server["args"]
            .as_array()
            .map(|args| args.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut child = Command::new(command)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .map_err(|error| {
                Stop::Mcp(format!("cannot start the MCP server {command}: {error}"))
            })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(Stop::Mcp("the MCP server has no pipes".to_owned()));
        };
        let mut client = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 0,
        };
        client.request(
            "initialize",
            &json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "fake-claude", "version": "0"},
            }),
        )?;
        client.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(client)
    }

    /// Calls the tool `name` with `arguments` and answers the response.
    fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, Stop> {
        self.request("tools/call", &json!({"name": name, "arguments": arguments}))
    }

    /// Sends the request `method` with `params` and reads lines until its
    /// response.
    fn request(&mut self, method: &str, params: &Value) -> Result<Value, Stop> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            let mut line = String::new();
            let read = self
                .stdout
                .read_line(&mut line)
                .map_err(|error| Stop::Mcp(format!("cannot read the MCP server: {error}")))?;
            if read == 0 {
                return Err(Stop::Mcp(format!(
                    "the MCP server ended before it answered {method}"
                )));
            }
            let message: Value = serde_json::from_str(&line)
                .map_err(|error| Stop::Mcp(format!("the MCP server wrote {line:?}: {error}")))?;
            if message.get("id") == Some(&json!(id)) {
                return Ok(message);
            }
        }
    }

    /// Writes `message` as one line.
    fn send(&mut self, message: &Value) -> Result<(), Stop> {
        self.stdin
            .write_all(format!("{message}\n").as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|error| Stop::Mcp(format!("cannot write to the MCP server: {error}")))
    }

    /// Closes the server's standard input, which ends it, and waits for it.
    fn close(self) {
        let Self {
            mut child, stdin, ..
        } = self;
        drop(stdin);
        let _ = child.wait();
    }
}

/// The answer Claude Code 2.1.353 takes from the result of its permission
/// prompt tool: the JSON of its one text block, when the result has no
/// structured content. Claude Code refuses any other result with
/// "Permission prompt tool returned an invalid result. Expected a single
/// text block param with type="text" and a string text value.", as the
/// M7 hand run recorded.
fn permission_answer(result: &Value) -> Option<Value> {
    if result.get("structuredContent").is_some() {
        return None;
    }
    let [block] = result["content"].as_array()?.as_slice() else {
        return None;
    };
    if block["type"] != "text" {
        return None;
    }
    serde_json::from_str(block["text"].as_str()?).ok()
}

/// Records this start in `path` and answers its 1-based number: the
/// position of its own record, so two starts that record at the same time
/// still get a number each.
/// Its record is the last one with its process ID, since no later start can
/// have that ID while it runs.
fn record_start(path: &PathBuf, args: &[String]) -> io::Result<usize> {
    let environment: Map<String, Value> = env::vars_os()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                Value::String(value.to_string_lossy().into_owned()),
            )
        })
        .collect();
    let mut record = json!({
        "args": args,
        "env": environment,
        "cwd": env::current_dir()?.to_string_lossy(),
        "pid": process::id(),
    });
    if let Some(config) = args
        .iter()
        .position(|arg| arg == "--mcp-config")
        .and_then(|index| args.get(index + 1))
    {
        record["mcp_config_path"] = json!(config);
        record["mcp_config_mode"] = json!(
            fs::metadata(config)
                .map(|metadata| metadata.permissions().mode() & 0o7777)
                .ok()
        );
        record["mcp_config"] = fs::read_to_string(config)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
    }
    append(path, &record)?;
    let pid = Value::from(process::id());
    fs::read_to_string(path)?
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            serde_json::from_str::<Value>(line).is_ok_and(|recorded| recorded["pid"] == pid)
        })
        .last()
        .map(|(index, _)| index + 1)
        .ok_or_else(|| io::Error::other("the start's own record is missing"))
}

/// Appends `value` to `path` as one line, in one write.
fn append(path: &PathBuf, value: &Value) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{value}\n").as_bytes())
}

/// Plays one step, whose files beside the fake `file` names by their
/// suffix; an error is a write that failed.
fn play(step: &Value, file: impl Fn(&str) -> PathBuf) -> io::Result<()> {
    if let Some(value) = step.get("emit") {
        return line(value.to_string().as_bytes());
    }
    if let Some(text) = step.get("raw").and_then(Value::as_str) {
        return line(text.as_bytes());
    }
    if let Some(length) = step.get("long_line").and_then(Value::as_u64) {
        let length = usize::try_from(length).unwrap_or(usize::MAX);
        return line(&vec![b'x'; length]);
    }
    if let Some(millis) = step.get("sleep_ms").and_then(Value::as_u64) {
        thread::sleep(Duration::from_millis(millis));
        return Ok(());
    }
    if let Some(text) = step.get("stderr").and_then(Value::as_str) {
        let mut stderr = io::stderr().lock();
        stderr.write_all(text.as_bytes())?;
        return stderr.write_all(b"\n");
    }
    if step.get("hang").and_then(Value::as_bool) == Some(true) {
        loop {
            keepalive()?;
        }
    }
    if let Some(name) = step.get("wait").and_then(Value::as_str) {
        let told = file(&format!(".{name}"));
        while !told.exists() {
            keepalive()?;
        }
    }
    Ok(())
}

/// Writes a line of an unknown type, which fails once standard output is
/// closed, and pauses 100 ms.
fn keepalive() -> io::Result<()> {
    line(json!({"type": "fake_keepalive"}).to_string().as_bytes())?;
    thread::sleep(Duration::from_millis(100));
    Ok(())
}

/// Writes `bytes` and a newline to standard output and flushes it.
fn line(bytes: &[u8]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(bytes)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
