use crate::{
    cancellation::Cancellation,
    ollama::{PromptOptions, ToolResult, Usage},
    sessions::TranscriptMessage,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

fn scratch_dir() -> io::Result<PathBuf> {
    let path = std::env::temp_dir().join(format!("eirene-copilot-{}", uuid::Uuid::new_v4()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path)?;
    Ok(path)
}

fn cli_command() -> Command {
    let executable = std::env::var_os("EIRENE_COPILOT_CLI")
        .or_else(|| std::env::var_os("COPILOT_CLI_PATH"))
        .unwrap_or_else(|| "copilot".into());
    let mut command = Command::new(executable);
    for name in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "COPILOT_GITHUB_TOKEN",
        "COPILOT_SDK_AUTH_TOKEN",
        "GITHUB_COPILOT_API_TOKEN",
        "COPILOT_API_URL",
        "BASH_ENV",
        "ENV",
    ] {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("COPILOT_PROVIDER_") {
            command.env_remove(name);
        }
    }
    command.env("COPILOT_TELEMETRY_DISABLED", "true");
    command
}

pub fn active_login(cancel: Option<&Cancellation>) -> io::Result<Option<String>> {
    Rpc::open(Duration::from_secs(10), cancel, None)?.login()
}

pub enum AccountAction {
    Use(String),
    SignIn,
    Switch,
    Reauthenticate(String),
    Logout(String),
}

pub fn account_choices(login: Option<String>) -> Vec<(String, AccountAction)> {
    let Some(login) = login else {
        return vec![("sign in to GitHub Copilot".into(), AccountAction::SignIn)];
    };
    let label: String = login.chars().filter(|ch| !ch.is_control()).collect();
    vec![
        (
            format!("{label} · active"),
            AccountAction::Use(login.clone()),
        ),
        ("sign in to another account".into(), AccountAction::SignIn),
        ("switch saved account".into(), AccountAction::Switch),
        (
            "sign in again to the active account".into(),
            AccountAction::Reauthenticate(login.clone()),
        ),
        (
            "sign out of the active account".into(),
            AccountAction::Logout(login),
        ),
    ]
}

impl AccountAction {
    // The CLI owns its credential store and presents its own OAuth and account prompts.
    pub fn run(self) -> io::Result<bool> {
        if let Self::Use(login) = self {
            crate::config::Config::set_copilot_login(Some(&login))?;
            return Ok(true);
        }
        if let Self::Logout(expected) | Self::Reauthenticate(expected) = &self {
            if !active_login(None)?.is_some_and(|login| login.eq_ignore_ascii_case(expected)) {
                return Err(io::Error::other(
                    "The active Copilot account changed; reopen the account menu",
                ));
            }
        }
        let scratch = scratch_dir()?;
        let mut command = cli_command();
        command.current_dir(&scratch).arg("--no-auto-update");
        match self {
            Self::SignIn | Self::Reauthenticate(_) => {
                command.arg("login");
            }
            Self::Switch | Self::Logout(_) => {
                let slash = if matches!(self, Self::Switch) {
                    "/user"
                } else {
                    "/logout"
                };
                println!(
                    "Complete the Copilot account action, then exit Copilot to return to Eirene."
                );
                command.args(["--interactive", slash]);
            }
            Self::Use(_) => unreachable!(),
        }
        let status = command.status();
        let _ = fs::remove_dir_all(&scratch);
        let status = status?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "Copilot account command exited with {status}"
            )));
        }
        let login = active_login(None)?;
        match self {
            Self::Logout(expected) => {
                if login.is_some_and(|login| login.eq_ignore_ascii_case(&expected)) {
                    return Err(io::Error::other(
                        "The active Copilot account is still signed in",
                    ));
                }
                crate::config::Config::set_copilot_login(None)?;
                Ok(false)
            }
            action => {
                let login =
                    login.ok_or_else(|| io::Error::other("No Copilot account is signed in"))?;
                if let Self::Reauthenticate(expected) = action {
                    if !login.eq_ignore_ascii_case(&expected) {
                        return Err(io::Error::other(
                            "Copilot signed in to a different account; use the account menu to select it",
                        ));
                    }
                }
                crate::config::Config::set_copilot_login(Some(&login))?;
                Ok(true)
            }
        }
    }
}

struct Rpc<'a> {
    child: Child,
    write: ChildStdin,
    frames: mpsc::Receiver<io::Result<Value>>,
    events: VecDeque<Value>,
    scratch: PathBuf,
    next: u64,
    protocol: u64,
    started: Instant,
    timeout: Duration,
    waiting: Option<(&'a crate::turn::UserWait, Duration)>,
    cancellation: Option<&'a Cancellation>,
}

impl<'a> Rpc<'a> {
    fn open(
        timeout: Duration,
        cancellation: Option<&'a Cancellation>,
        waiting: Option<&'a crate::turn::UserWait>,
    ) -> io::Result<Self> {
        if let Some(cancel) = cancellation {
            cancel.check()?;
        }
        let scratch = scratch_dir()?;
        let mut command = cli_command();
        command
            .args([
                "--headless",
                "--stdio",
                "--no-auto-update",
                "--log-level",
                "error",
            ])
            .current_dir(&scratch)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                let _ = fs::remove_dir_all(&scratch);
                return Err(io::Error::other(format!(
                    "could not launch the GitHub Copilot CLI: {err}"
                )));
            }
        };
        let write = child.stdin.take().unwrap();
        let mut read = BufReader::new(child.stdout.take().unwrap());
        let (send, frames) = mpsc::sync_channel(64);
        std::thread::spawn(move || {
            loop {
                let frame = read_frame(&mut read);
                let failed = frame.is_err();
                if send.send(frame).is_err() || failed {
                    break;
                }
            }
        });
        let mut rpc = Self {
            child,
            write,
            frames,
            events: VecDeque::new(),
            scratch,
            next: 0,
            protocol: 0,
            started: Instant::now(),
            timeout,
            waiting: waiting.map(|clock| (clock, clock.elapsed())),
            cancellation,
        };
        let mut protocol = rpc.request("connect", json!({"supportedTaskKinds": ["agent"]}));
        if protocol
            .as_ref()
            .is_err_and(|err| err.kind() == io::ErrorKind::Unsupported)
        {
            protocol = rpc.request("ping", json!({}));
        }
        rpc.protocol = protocol?["protocolVersion"].as_u64().unwrap_or(0);
        if !matches!(rpc.protocol, 3 | 4) {
            return Err(io::Error::other(
                "the installed GitHub Copilot CLI does not support SDK protocol version 3 or 4",
            ));
        }
        Ok(rpc)
    }

    fn login(&mut self) -> io::Result<Option<String>> {
        let auth = self.request("auth.getStatus", json!({}))?;
        Ok(auth["login"]
            .as_str()
            .filter(|login| !login.is_empty())
            .filter(|_| auth["isAuthenticated"] == true && auth["authType"] != "gh-cli")
            .map(str::to_owned))
    }

    fn authenticated(
        timeout: Duration,
        cancellation: Option<&'a Cancellation>,
        waiting: Option<&'a crate::turn::UserWait>,
    ) -> io::Result<Self> {
        let mut rpc = Self::open(timeout, cancellation, waiting)?;
        let active = rpc
            .login()?
            .ok_or_else(|| io::Error::other("sign in using /connect copilot"))?;
        if crate::config::Config::load()?.setting("providers")["copilot"]["login"]
            .as_str()
            .filter(|login| !login.is_empty())
            .is_some_and(|login| !active.eq_ignore_ascii_case(login))
        {
            return Err(io::Error::other(
                "the active Copilot login differs from the configured account; use /connect copilot",
            ));
        }
        Ok(rpc)
    }

    fn send(&mut self, value: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec(value)?;
        write!(self.write, "Content-Length: {}\r\n\r\n", bytes.len())?;
        self.write.write_all(&bytes)?;
        self.write.flush()
    }

    fn receive(&self) -> io::Result<Value> {
        loop {
            if let Some(cancel) = self.cancellation {
                cancel.check()?;
            }
            let wall_time = self.started.elapsed();
            let elapsed = self.waiting.map_or(wall_time, |(clock, before)| {
                clock.active_time(wall_time, before)
            });
            let remaining = self.timeout.saturating_sub(elapsed);
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "GitHub Copilot timed out",
                ));
            }
            match self
                .frames
                .recv_timeout(remaining.min(Duration::from_millis(50)))
            {
                Ok(frame) => return frame,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("GitHub Copilot closed its connection"));
                }
            }
        }
    }

    fn reply(&mut self, id: &Value, result: Value) -> io::Result<()> {
        self.send(&json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    fn deny(&mut self, id: &Value, method: &str) -> io::Result<()> {
        if method == "permission.request" {
            self.reply(id, json!({"kind":"denied-interactively-by-user"}))
        } else {
            self.send(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Request is unavailable"}}))
        }
    }

    fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let row = self.receive()?;
            if row["method"].is_null() && row["id"] == id {
                if let Some(code) = row["error"]["code"].as_i64() {
                    return Err(io::Error::new(
                        if code == -32601 {
                            io::ErrorKind::Unsupported
                        } else {
                            io::ErrorKind::Other
                        },
                        rpc_error_message(method, code, &row["error"]),
                    ));
                }
                return Ok(row["result"].clone());
            }
            if let Some(method) = row["method"].as_str() {
                if !row["id"].is_null() {
                    self.deny(&row["id"], method)?;
                } else if method == "session.event" {
                    if self.events.len() >= 1024 {
                        return Err(io::Error::other(
                            "GitHub Copilot sent too many pending events",
                        ));
                    }
                    self.events.push_back(row);
                }
            }
        }
    }
}

impl Drop for Rpc<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.scratch);
    }
}

pub(crate) fn read_frame(input: &mut impl BufRead) -> io::Result<Value> {
    let mut length = None;
    for _ in 0..16 {
        let mut line = String::new();
        if input.take(4096).read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "GitHub Copilot closed its connection",
            ));
        }
        if matches!(line.as_str(), "\r\n" | "\n") {
            let length = length
                .filter(|n| *n <= 16 * 1024 * 1024)
                .ok_or_else(|| io::Error::other("invalid Copilot message length"))?;
            let mut bytes = vec![0; length];
            input.read_exact(&mut bytes)?;
            return Ok(serde_json::from_slice(&bytes)?);
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    Err(io::Error::other("invalid Copilot frame header"))
}

fn rpc_error_message(method: &str, code: i64, error: &Value) -> String {
    if method == "models.list" {
        // The CLI may put its HTTP error in structured data or serialize it into
        // the JSON-RPC message. Never display the raw body or response headers.
        let message = error["message"].as_str().unwrap_or_default();
        let http_status = error["data"]["status"].as_u64().or_else(|| {
            [401, 403, 429].into_iter().find(|status| {
                message.contains(&format!(r#""status":{status},"#))
                    || message.contains(&format!(r#""status": {status},"#))
            })
        });
        match http_status {
            Some(401) => return "GitHub Copilot rejected the catalog credentials (HTTP 401). Sign in again using /login in the Copilot CLI.".into(),
            Some(403) => return "GitHub Copilot denied access to the model catalog (HTTP 403). Check Copilot CLI access for the signed-in account.".into(),
            Some(429) => return "GitHub Copilot rate-limited the model catalog request (HTTP 429). Try connecting again later.".into(),
            _ => {}
        }
    }
    format!("GitHub Copilot {method} failed ({code})")
}

pub fn models(cancel: Option<&Cancellation>) -> io::Result<Vec<String>> {
    let reply = Rpc::authenticated(Duration::from_secs(60), cancel, None)?
        .request("models.list", json!({}))?;
    let mut names = Vec::new();
    for row in reply["models"].as_array().into_iter().flatten() {
        if let Some(name) = row["id"].as_str()
            && !names.iter().any(|other| other == name)
        {
            names.push(name.into());
        }
    }
    if names.is_empty() {
        names.push("auto".to_owned());
    }
    Ok(names)
}

pub fn prompt(
    model: &str,
    messages: &[TranscriptMessage],
    timeout: Duration,
    cancel: Option<&Cancellation>,
    options: PromptOptions<'_>,
    capi: Value,
    mut on_text: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Usage> {
    let mut rpc = Rpc::authenticated(timeout, cancel, options.user_wait)?;
    let session = uuid::Uuid::new_v4().to_string();
    let system = messages
        .first()
        .filter(|row| row.role == "system")
        .map_or(crate::user_shell::GUIDANCE, |row| row.content.as_str());
    let specs = options.response_tools.map_or(&[][..], |tools| tools.specs);
    let tools = specs
        .iter()
        .filter(|spec| spec["name"] != "ask_user")
        .map(|spec| {
            let mut spec = spec.clone();
            spec["skipPermission"] = json!(true);
            spec["overridesBuiltInTool"] = json!(true);
            spec
        })
        .collect::<Vec<_>>();
    let mut allowed = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .map(|name| format!("custom:{name}"))
        .collect::<Vec<_>>();
    if options.ask_user.is_some() {
        allowed.push("ask_user".into());
    }
    let excluded = if options.ask_user.is_some() {
        vec!["mcp:*"]
    } else {
        vec!["builtin:*", "mcp:*"]
    };
    let mut config = json!({
        "sessionId":session,"model":model,"workingDirectory":rpc.scratch,
        "systemMessage":{"mode":"replace","content":system},
        "enableConfigDiscovery":false,
    });
    let protocol_options = if rpc.protocol == 4 {
        json!({
            "tools":{"definitions":tools,"availableTools":allowed,"excludedTools":excluded},
            "events":{"streaming":true},
            "permissions":{"request":true},
            "interaction":{"requestUserInput":options.ask_user.is_some()},
            "github":{"capi":capi,"telemetryEnabled":false},
            "skills":{"enabled":false,"includedBuiltinSkills":[]},
            "agents":{"includedBuiltinAgents":[]},
            "hooks":{"enableRepositoryHooks":false},
            "instructions":{"skipCustomInstructions":true,"onDemandDiscovery":false},
            "git":{"enableHostGitOperations":false},
            "mcp":{"oauthTokenStorage":"in-memory"},
            "state":{"enableCrossSessionStore":false,"skipEmbeddingRetrieval":true,"infiniteSessions":{"enabled":false}},
            "execution":{"autopilot":{"continuationEnabled":false,"maxContinues":0}},
        })
    } else {
        json!({
            "streaming":true,"capi":capi,"tools":tools,"availableTools":allowed,"excludedTools":excluded,
            "requestPermission":true,"requestUserInput":options.ask_user.is_some(),
            "skipCustomInstructions":true,"enableSessionStore":false,
            "enableSkills":false,"enableFileHooks":false,"enableHostGitOperations":false,
            "enableOnDemandInstructionDiscovery":false,"enableSessionTelemetry":false,
            "skipEmbeddingRetrieval":true,"mcpOAuthTokenStorage":"in-memory","infiniteSessions":{"enabled":false}
        })
    };
    config
        .as_object_mut()
        .unwrap()
        .extend(protocol_options.as_object().unwrap().clone());
    if rpc.request("session.create", config)?["sessionId"] != session {
        return Err(io::Error::other(
            "Copilot did not create the requested session",
        ));
    }
    let (last, history) = messages
        .split_last()
        .ok_or_else(|| io::Error::other("empty Copilot prompt"))?;
    let history = history
        .iter()
        .filter(|row| row.role != "system")
        .collect::<Vec<_>>();
    let prompt = if history.is_empty() {
        last.content.clone()
    } else {
        format!(
            "Earlier conversation (JSON):\n{}\n\n{}",
            serde_json::to_string(&history)?,
            last.content
        )
    };
    rpc.request("session.send", json!({"sessionId":session,"prompt":prompt}))?;
    let mut usage = Usage::default();
    let mut message = Value::Null;
    let mut streamed = String::new();
    let mut has_text = false;
    let mut calls = 0;
    let mut handled = std::collections::HashSet::new();
    loop {
        let row = match rpc.events.pop_front() {
            Some(row) => row,
            None => rpc.receive()?,
        };
        let data = &row["params"];
        let method = row["method"].as_str().unwrap_or_default();
        if !row["id"].is_null() && row["method"].is_string() {
            if method == "userInput.request"
                && data["sessionId"] == session
                && let Some(ask) = options.ask_user
            {
                let choices: Vec<String> = serde_json::from_value(
                    data.get("choices").cloned().unwrap_or_else(|| json!([])),
                )?;
                let answer = ask(
                    data["question"].as_str().unwrap_or_default(),
                    choices.clone(),
                    data["allowFreeform"] != false,
                )?;
                rpc.reply(&row["id"], json!({"answer":answer.unwrap_or_else(|| "Question dismissed".into()),"wasFreeform":true}))?;
            } else {
                rpc.deny(&row["id"], method)?;
            }
            continue;
        }
        if method != "session.event" || data["sessionId"] != session {
            continue;
        }
        let event = &data["event"];
        let data = &event["data"];
        match event["type"].as_str().unwrap_or_default() {
            kind @ ("assistant.message_delta" | "assistant.message") => {
                let delta = kind.ends_with("_delta");
                let chunk = data[if delta { "deltaContent" } else { "content" }]
                    .as_str()
                    .unwrap_or_default();
                if chunk.is_empty() {
                    continue;
                }
                if message != data["messageId"] {
                    if has_text {
                        on_text("\n\n")?;
                    }
                    message = data["messageId"].clone();
                    streamed.clear();
                }
                let suffix = if delta {
                    chunk
                } else {
                    chunk.strip_prefix(&streamed).unwrap_or_default()
                };
                if !suffix.is_empty() {
                    on_text(suffix)?;
                    streamed.push_str(suffix);
                    has_text = true;
                }
            }
            "assistant.usage" => {
                usage.input_tokens = usage
                    .input_tokens
                    .saturating_add(data["inputTokens"].as_u64().unwrap_or(0));
                usage.output_tokens = usage
                    .output_tokens
                    .saturating_add(data["outputTokens"].as_u64().unwrap_or(0));
                usage.cached_input_tokens = usage
                    .cached_input_tokens
                    .saturating_add(data["cacheReadTokens"].as_u64().unwrap_or(0));
                if crate::ollama::token_budget_reached(options.token_budget, &usage) {
                    usage.truncated = true;
                    return Ok(usage);
                }
            }
            "external_tool.requested" => {
                let Some(request_id) = data["requestId"].as_str() else {
                    return Err(io::Error::other("Copilot tool request omitted its ID"));
                };
                if !handled.insert(request_id.to_owned()) {
                    continue;
                }
                calls += 1;
                if calls > options.max_steps.unwrap_or(64) {
                    return Err(io::Error::other("tool round limit reached"));
                }
                let name = data["toolName"].as_str().unwrap_or_default();
                let args = data.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let result = if let Some(tools) = options.response_tools
                    && specs.iter().any(|spec| spec["name"] == name)
                    && args.is_object()
                {
                    (tools.call)(name, &args)?
                } else {
                    ToolResult {
                        output: "Tool is unavailable".into(),
                        error: true,
                        image: None,
                    }
                };
                let mut result_payload = json!({"textResultForLlm":result.output,"resultType":if result.error {"failure"}else{"success"},"toolTelemetry":{}});
                if let Some(image) = result.image {
                    result_payload["binaryResultsForLlm"] =
                        json!([{"data":image["data"],"mimeType":image["mime_type"]}]);
                }
                rpc.request(
                    "session.tools.handlePendingToolCall",
                    json!({"sessionId":session,"requestId":request_id,"result":result_payload}),
                )?;
            }
            "permission.requested" => {
                if let Some(id) = data["requestId"].as_str() {
                    rpc.request("session.permissions.handlePendingPermissionRequest", json!({"sessionId":session,"requestId":id,"result":{"kind":"denied-interactively-by-user"}}))?;
                }
            }
            "session.error" => {
                return Err(io::Error::other(
                    "GitHub Copilot could not complete the request",
                ));
            }
            "session.idle" => {
                if let Some(tools) = options.response_tools
                    && let Some(output) = (tools.background)()?
                {
                    rpc.request("session.send", json!({"sessionId":session,"prompt":output}))?;
                    continue;
                }
                return if has_text {
                    Ok(usage)
                } else {
                    Err(io::Error::other("GitHub Copilot returned no answer"))
                };
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::read_frame;
    use std::io::Cursor;

    #[test]
    fn explains_catalog_rejection_without_exposing_response_details() {
        let error = serde_json::json!({
            "message": r#"GenericFailure, {"kind":"http","status":403,"body":"private upstream details"}"#
        });
        let message = super::rpc_error_message("models.list", -32603, &error);
        assert!(message.contains("HTTP 403"));
        assert!(!message.contains("private upstream details"));
    }

    #[test]
    fn validates_copilot_framing() {
        let mut stream =
            Cursor::new(b"Content-Length: 8\r\n\r\n{\"id\":1}Content-Length: 8\r\n\r\n{\"id\":2}");
        assert_eq!(read_frame(&mut stream).unwrap()["id"], 1);
        assert_eq!(read_frame(&mut stream).unwrap()["id"], 2);
        assert!(read_frame(&mut Cursor::new(b"Content-Length: 20000000\r\n\r\n")).is_err());
    }
}
