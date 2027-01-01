mod edit;
pub(crate) use edit::preview_edit;
#[cfg_attr(windows, path = "native_tools/files_windows.rs")]
mod files;
#[cfg(windows)]
pub(crate) use files::remove_at;
mod patch;
mod read;
mod search;
#[cfg(test)]
mod tests;

use super::*;
pub(crate) use files::{open_workspace_path, read_at, write_at};
pub(crate) use patch::{patch_paths, preview_patch};
use std::time::Instant;

pub(super) fn isolated(workspace: &Path, writable: bool) -> io::Result<Command> {
    isolated_with(workspace, writable, &[], &[], &[], false)
}

pub(super) fn isolated_with(
    workspace: &Path,
    writable: bool,
    reads: &[PathBuf],
    writes: &[PathBuf],
    env: &[(&str, &str)],
    network: bool,
) -> io::Result<Command> {
    isolated_at(workspace, workspace, writable, reads, writes, env, network)
}

pub(super) fn isolated_at(
    workspace: &Path,
    working: &Path,
    writable: bool,
    reads: &[PathBuf],
    writes: &[PathBuf],
    env: &[(&str, &str)],
    network: bool,
) -> io::Result<Command> {
    crate::sandbox::helper(workspace, working, writable, reads, writes, env, network)
}

#[cfg(unix)]
pub fn sandbox_status(
    workspace: &Path,
    writable: bool,
    network: bool,
) -> (&'static str, &'static str, String) {
    let runtime = crate::sandbox::platform();
    // Probe the actual launch profile without displaying host addresses,
    // paths to sockets, or any environment variable contents.
    let probe = r#"
        if [ -n "$DISPLAY$WAYLAND_DISPLAY" ]; then
            echo "Display variables present (connectivity untested)."
        else
            echo "Display variables absent."
        fi
        if [ -z "$XDG_RUNTIME_DIR" ] || [ ! -d "$XDG_RUNTIME_DIR" ]; then
            echo "XDG runtime directory unavailable."
        elif [ -w "$XDG_RUNTIME_DIR" ]; then
            echo "XDG runtime directory reports writable."
        else
            echo "XDG runtime directory reports read-only."
        fi
    "#;
    let result = crate::sandbox::unix_shell(workspace, workspace, probe, writable, network, false)
        .and_then(|mut probe| scheduler::checked(&mut probe, Duration::from_secs(8)));
    match result {
        Ok(scope) => (
            runtime,
            "Ready",
            format!(
                "Kernel isolation is available.\n{scope}{}",
                if cfg!(target_os = "linux") {
                    "\nProcess lists may be isolated from the host."
                } else {
                    ""
                }
            ),
        ),
        Err(err) => (
            runtime,
            "Unavailable",
            format!("{err}\nIsolated commands require a working platform sandbox."),
        ),
    }
}

pub struct Tools<'a> {
    #[cfg(windows)]
    operation_key: Option<&'a str>,
    reviewed_session: Option<&'a str>,
    workspace: &'a Path,
    task: &'a Task,
    deadline: Instant,
    network: bool,
}

impl<'a> Tools<'a> {
    #[cfg(windows)]
    pub(super) fn with_operation(mut self, key: Option<&'a str>) -> Self {
        self.operation_key = key;
        self
    }
    pub(super) fn reviewed(mut self, session: &'a str) -> Self {
        self.reviewed_session = Some(session);
        self
    }
    pub fn new(task: &'a Task, workspace: &'a Path) -> Self {
        Self {
            workspace,
            task,
            deadline: Instant::now() + Duration::from_secs(task.timeout.into()),
            reviewed_session: None,
            #[cfg(windows)]
            operation_key: None,
            network: false,
        }
    }

    pub(super) fn with_deadline(
        task: &'a Task,
        workspace: &'a Path,
        deadline: Instant,
        network: bool,
    ) -> Self {
        Self {
            task,
            workspace,
            deadline,
            reviewed_session: None,
            #[cfg(windows)]
            operation_key: None,
            network,
        }
    }

    fn allowed(&self, group: &str) -> bool {
        self.task.tools.iter().any(|item| item == group)
    }

    pub fn specs(&self) -> Vec<Value> {
        let spec = |name: &str, description: &str, fields: &[&str]| {
            let properties = fields
                .iter()
                .map(|field| (*field, json!({"type": "string"})))
                .collect::<BTreeMap<_, _>>();
            json!({"name": name, "description": description,
                "parameters": {"type":"object", "properties": properties, "required": fields}})
        };
        let mut specs = vec![
            json!({"name":"read","description":"Read numbered text or list directories. Workspace, absolute and ~/ paths allowed except protected credentials and agent data. Continue via offset after 2000 lines or 50 KiB.",
            "parameters":{"type":"object","required":["path"],"properties":{
                "path":{"type":"string"},"offset":{"type":"integer","minimum":1,"description":"First line or entry (1-based)"},
                "limit":{"type":"integer","minimum":1,"maximum":2000},
                "tail":{"type":"boolean","description":"Last limit lines or entries"},"pattern":{"type":"string","description":"Line or entry regex"}
            }}}),
        ];
        for (name, description) in [
            ("glob", "Recursive glob under path, e.g. **/*.{rs,toml}."),
            ("grep", "Search file or directory text by regex or literal."),
        ] {
            specs.push(json!({"name":name,"description":description,
            "parameters":{"type":"object","required":["pattern"],"properties":{
                "path":{"type":"string"},"pattern":{"type":"string"},
                "includeIgnored":{"type":"boolean","description":"Include .git, node_modules, target, .venv, __pycache__ and .cache directories"},
                "caseSensitive":{"type":"boolean","description":"Defaults to true"},
                "limit":{"type":"integer","minimum":1,"maximum":100}
            }}}));
            if name == "grep" {
                let props = &mut specs.last_mut().unwrap()["parameters"]["properties"];
                props["literal"] = json!({"type":"boolean","description":"Disable regex"});
                props["include"] = json!({"type":"string","description":"Filename glob, e.g. *.rs or src/**/*.js"});
                props["context"] = json!({
                    "type":"integer","minimum":0,"maximum":12,"description":"Context lines per match"
                });
            }
        }
        specs.push(json!({"name":"workspace_context","description":"Gather matching workspace source snippets with line numbers. Optionally include the Git diff for the search path and a language-server definition or reference lookup.",
            "parameters":{"type":"object","properties":{
                "pattern":{"type":"string","description":"Regular expression to search for"},
                "path":{"type":"string","description":"Workspace-relative directory to search"},
                "context_lines":{"type":"integer","minimum":0,"maximum":8},
                "include_diff":{"type":"boolean"},
                "symbol":{"type":"object","properties":{
                    "path":{"type":"string"},"name":{"type":"string"},"line":{"type":"integer"},
                    "column":{"type":"integer"},"kind":{"type":"string","enum":["definition","references"]}
                },"required":["path"]}
            },"required":["pattern"]}}));
        #[cfg(windows)]
        if self.task.access != "full-access" {
            let context = specs.last_mut().unwrap();
            context["description"] =
                json!("Gather matching workspace source snippets with line numbers.");
            let properties = context["parameters"]["properties"].as_object_mut().unwrap();
            properties.remove("symbol");
            properties.remove("include_diff");
        }
        if self.allowed("edit") {
            specs.push(spec(
                "apply_patch",
                "Apply *** Begin Patch ... *** End Patch with *** Add File: path (+ lines), *** Delete File: path, or *** Update File: path (@@ hunks using space, -, + prefixes). Include unique exact context. Git unified diffs also work.",
                &["patch"],
            ));
            specs.push(json!({"name":"edit","description":"Replace exact text. Keep indentation and omit line-number prefixes. Match one location or use replaceAll for all. Existing LF or CRLF endings are preserved.",
                "parameters":{"type":"object","properties":{"path":{"type":"string"},"oldString":{"type":"string"},"newString":{"type":"string"},"replaceAll":{"type":"boolean"}},"required":["path","oldString","newString"]}}));
            specs.push(spec(
                "write",
                "Write UTF-8 file and create missing parents.",
                &["path", "content"],
            ));
        }
        if self.allowed("commands") {
            specs.extend(process_read_specs());
            specs.extend([
                json!({"name":"start_process","description":"Start background command. Enable interactive for write_stdin.",
                    "parameters":{"type":"object","properties":{"command":{"type":"string"},"interactive":{"type":"boolean"}},"required":["command"]}}),
                spec("write_stdin", "Send interactive input including any required newline.", &["process_id", "input"]),
                spec("stop_process", "Stop a managed process.", &["process_id"]),
            ]);
            let mut shell = crate::sandbox::command_spec();
            shell["name"] = json!("shell");
            #[cfg(windows)]
            {
                if self.network && self.allowed("edit") && self.task.access != "full-access" {
                    shell["parameters"]["properties"]["arguments"] = json!({"type":"array","items":{"type":"string"},"description":"Native Developer only: supply exact arguments to run command as an executable without a shell."});
                }
                shell["description"] = json!(
                    "Run the configured Windows shell (default PowerShell). Strict stages changes until exit."
                );
            }
            #[cfg(unix)]
            {
                shell["description"] = json!(
                    "Run in workspace or workdir with Bash pipefail. Guard expected failures with if or ||. Timed-out commands continue in background."
                );
            }
            shell["parameters"]["properties"]["timeout"] = json!({"type":"integer","minimum":1,"maximum":3600000,"description":"Timeout in milliseconds"});
            shell["parameters"]["properties"]["workdir"] =
                json!({"type":"string","description":"Workspace-relative or absolute directory"});
            specs.push(shell);
        }
        if self.allowed("web") {
            specs.push(spec(
                "web_search",
                "Search the web using the configured search providers.",
                &["query"],
            ));
        }
        if self.allowed("agents") {
            specs.push(spec(
                "ask_agent",
                "Delegate a read-only question about the workspace to a separate model turn.",
                &["prompt"],
            ));
        }
        specs
    }

    pub fn call(&self, name: &str, params: &Value) -> crate::providers::ToolResult {
        self.call_cancellable(name, params, None, None)
    }

    pub(super) fn call_cancellable(
        &self,
        name: &str,
        params: &Value,
        cancel: Option<&crate::cancellation::Cancellation>,
        stream: Option<&dyn Fn(&str)>,
    ) -> crate::providers::ToolResult {
        if self.reviewed_session.is_none() {
            use super::permissions::{Decision, check};
            let result = check(self.workspace, self.task, &self.task.id, name, params);
            if !matches!(result, Ok(Decision::Default | Decision::Allow)) {
                return crate::providers::ToolResult {
                    error: true,
                    image: None,
                    output: match result {
                        Ok(Decision::Ask | Decision::ConfirmCommand) => {
                            "Interactive permission required.".into()
                        }
                        Err(e) => e.to_string(),
                        _ => "Denied by user permission policy.".into(),
                    },
                };
            }
        }
        if name == "read_image" {
            return match self.image(params["path"].as_str().unwrap_or_default(), cancel) {
                Ok(image) => crate::providers::ToolResult {
                    error: false,
                    image: Some(image),
                    output: "Loaded workspace image.".into(),
                },
                Err(err) => crate::providers::ToolResult {
                    error: true,
                    image: None,
                    output: err.to_string(),
                },
            };
        }
        let result = self.run(name, params, cancel, stream);
        crate::providers::ToolResult {
            error: result.is_err(),
            image: None,
            output: result.unwrap_or_else(|err| err.to_string()),
        }
    }

    fn image(
        &self,
        input: &str,
        cancel: Option<&crate::cancellation::Cancellation>,
    ) -> io::Result<Value> {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Image deadline reached",
            ));
        }
        let full = self.task.access == "full-access";
        let path = crate::workspace_path::resolve_read(self.workspace, input, full)?;
        read::image(files::open_path(self.workspace, &path, full)?)
    }

    fn run(
        &self,
        name: &str,
        params: &Value,
        cancel: Option<&crate::cancellation::Cancellation>,
        stream: Option<&dyn Fn(&str)>,
    ) -> io::Result<String> {
        let arg = |name: &str| {
            params[name]
                .as_str()
                .ok_or_else(|| error(format!("expected {name}")))
        };
        let check = || {
            if let Some(cancel) = cancel {
                cancel.check()?;
            }
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Tool execution deadline reached",
                ));
            }
            Ok(())
        };
        check()?;
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        let full = self.task.access == "full-access";
        // Read-only tools may reach outside the workspace; the resolve_read
        // policy keeps protected credentials and agent data out.
        let resolve = |input| crate::workspace_path::resolve_read(self.workspace, input, full);
        match name {
            "read_file" | "list_dir" | "list_files" => {
                let path = if name == "read_file" || !params["path"].is_null() {
                    resolve(arg("path")?)?
                } else {
                    resolve(".")?
                };
                let file = files::open_path(self.workspace, &path, full)?;
                read::page(file, params, check)
            }
            "glob" | "search_text" | "workspace_context" => {
                let base = if params["path"].is_null() {
                    resolve(".")?
                } else {
                    resolve(arg("path")?)?
                };
                let snippets = search::query(self.workspace, &base, full, name, params, check)?;
                if name != "workspace_context" {
                    return Ok(snippets);
                }
                let mut output = format!(
                    "Source matches\n{}",
                    if snippets.is_empty() {
                        "(none)"
                    } else {
                        &snippets
                    }
                );
                // Saved calls can still contain options omitted from the schema.
                #[cfg(windows)]
                if !full {
                    if params["symbol"].is_object() {
                        output.push_str("\n\nSymbol locations\nUnavailable: sandboxed Windows search cannot launch a language server.");
                    }
                    if params["include_diff"] == true {
                        output.push_str("\n\nGit diff against HEAD\nUnavailable: sandboxed Windows search cannot launch host Git.");
                    }
                    return Ok(output);
                }
                if params["symbol"].is_object() {
                    let evidence = super::language_tools::call(
                        "symbol_info",
                        &params["symbol"],
                        self.workspace,
                        self.deadline,
                        cancel,
                    );
                    append_context(&mut output, "Symbol locations", evidence)?;
                }
                if params["include_diff"] == true {
                    let evidence = if !full
                        && crate::sandbox::ReadPolicy::new(self.workspace).overlaps(&base)
                    {
                        Err(error(
                            "This diff could include protected paths. Narrow the search path to a source directory.",
                        ))
                    } else {
                        diff_context(self.workspace, &base, self.deadline, cancel)
                    };
                    append_context(&mut output, "Git diff against HEAD", evidence)?;
                }
                Ok(output)
            }
            "web_search" if self.allowed("web") => extensions::web_search(arg("query")?, remaining),
            "ask_agent" if self.allowed("agents") => {
                let mut child = self.task.clone();
                child.access = "sandboxed".into();
                child.tools = vec!["read".into()];
                let sessions = home()?.join("sessions");
                let turn = crate::turn::Turn::prepare(crate::turn::Request {
                    directory: &sessions,
                    resume: None,
                    pending_id: None,
                    workspace: Some(self.workspace),
                    provider: Some(child.provider.as_str()).filter(|s| !s.is_empty()),
                    model: Some(child.model.clone()).filter(|s| !s.is_empty()),
                    timeout: Some(remaining.as_secs().max(1) as u32),
                    max_tokens: None,
                })?;
                let tools = Tools {
                    workspace: self.workspace,
                    task: &child,
                    deadline: self.deadline,
                    reviewed_session: None,
                    network: false,
                };
                let mut output = String::new();
                turn.execute_routine(
                    arg("prompt")?,
                    &tools.specs(),
                    &|name, params| Ok(tools.call(name, params)),
                    "",
                    &mut output,
                )?;
                Ok(output.chars().take(32_000).collect())
            }
            "list_processes" => Ok(crate::process_menu::workspace_list(self.workspace)),
            "poll_process" => crate::process_menu::poll(arg("process_id")?, self.workspace),
            "write_stdin" if self.allowed("commands") => {
                crate::process_menu::write_stdin(arg("process_id")?, self.workspace, arg("input")?)
            }
            "apply_patch" if self.allowed("edit") => {
                patch::apply(self.workspace, arg("patch")?, remaining, cancel)
            }
            "stop_process" if self.allowed("commands") => {
                crate::process_menu::stop(arg("process_id")?, Some(self.workspace))?;
                Ok("Stop requested.".into())
            }
            "edit_files" if self.allowed("edit") => edit::batch(self.workspace, params, check),
            "write_file" | "edit_file" if self.allowed("edit") => {
                edit::write(self.workspace, params, full, name == "edit_file", check)
            }
            "run_command" | "start_process" => {
                if !self.allowed("commands") {
                    return Err(error("tool is disabled"));
                }
                if crate::sandbox::escalation(params)?.is_some() && !full {
                    return Err(error("sandbox escalation requires interactive approval"));
                }
                let script = arg("command")?;
                if script.trim().is_empty() {
                    return Err(error("Expected a non-empty command"));
                }
                let timeout = crate::sandbox::command_timeout(params)?;
                let working = if params["workdir"].is_null() {
                    self.workspace.to_path_buf()
                } else {
                    let dir = resolve(arg("workdir")?)?;
                    if !full && !dir.starts_with(self.workspace) {
                        return Err(error("workdir must stay inside the workspace"));
                    }
                    dir
                };
                if !working.is_dir() {
                    return Err(error(format!("{} is not a directory", working.display())));
                }
                if self.network
                    && !full
                    && params["arguments"].is_null()
                    && name == "run_command"
                    && params["execution"] != "background"
                    && let Some(mut cmd) = github::read(script, self.workspace)
                {
                    return scheduler::checked_streaming(
                        &mut cmd,
                        timeout.min(self.deadline.saturating_duration_since(Instant::now())),
                        cancel,
                        stream,
                    );
                }
                #[cfg(windows)]
                if full && crate::sandbox::escalation(params)?.is_some() {
                    let mut cmd = Command::new(crate::sandbox::powershell_path()?);
                    cmd.current_dir(&working);
                    crate::sandbox::powershell(&mut cmd, script)?;
                    let (output, status) = crate::sandbox::capture_windows(
                        cmd,
                        self.deadline
                            .saturating_duration_since(Instant::now())
                            .min(timeout),
                        cancel,
                    )?;
                    if let Some(emit) = stream {
                        emit(&output);
                    }
                    return if status.success() {
                        Ok(output)
                    } else {
                        Err(error(format!("{status}\n{output}")))
                    };
                }
                #[cfg(unix)]
                let mut command = crate::sandbox::session_shell(
                    self.workspace,
                    &working,
                    script,
                    self.allowed("edit"),
                    self.network,
                    full,
                    self.reviewed_session.or(Some(&self.task.id)),
                )?;
                #[cfg(windows)]
                let mut command = {
                    let config = crate::config::Config::load()?;
                    if !full && self.allowed("edit") && self.network && !config.isolate_network() {
                        use super::permissions::{self, Decision};
                        let session = self.reviewed_session.unwrap_or(&self.task.id);
                        if let Some(key) = self.operation_key {
                            if permissions::command_key(
                                &config,
                                self.workspace,
                                self.task,
                                session,
                                name,
                                params,
                            )? != key
                            {
                                return Err(error(
                                    "Native execution policy changed; review this command again",
                                ));
                            }
                        } else if !matches!(
                            permissions::check_config(
                                &config,
                                self.workspace,
                                self.task,
                                session,
                                name,
                                params
                            )?,
                            Decision::Default | Decision::Allow
                        ) {
                            return Err(error(
                                "Native command not authorized for unattended execution",
                            ));
                        }
                        crate::sandbox::windows::native::command(
                            self.workspace,
                            &working,
                            session,
                            params,
                            &config,
                        )?
                    } else {
                        if !params["arguments"].is_null() {
                            return Err(error(
                                "Direct arguments require authorized, writable, online Native Developer mode",
                            ));
                        }
                        crate::sandbox::unix_shell(
                            self.workspace,
                            &working,
                            script,
                            self.allowed("edit"),
                            self.network,
                            full,
                        )?
                    }
                };
                let remaining = self
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .min(timeout);
                check()?;
                if name == "start_process" || params["execution"] == "background" {
                    return crate::process_menu::start(
                        command,
                        self.workspace,
                        script,
                        remaining,
                        params["interactive"] == true,
                    )
                    .map(|id| format!("Process started: {id}"));
                }
                let soft = scheduler::Soft {
                    workspace: self.workspace,
                    label: script,
                    deadline: self.deadline,
                };
                match scheduler::shell_output(
                    &mut command,
                    remaining,
                    cancel,
                    stream,
                    !full,
                    Some(soft),
                )? {
                    scheduler::ShellOutcome::Finished(text) => Ok(text),
                    scheduler::ShellOutcome::Backgrounded { id, partial } => Ok(format!(
                        "Still running as managed process {id}. The command outlived its {:.1}s foreground limit and keeps running in the background.\n\nPartial output so far:\n{partial}\n\nCheck progress with poll_process (process_id {id}), send input with write_stdin, or stop it with stop_process. If you end your turn while it runs, you will be woken with its result.",
                        remaining.as_secs_f64()
                    )),
                }
            }
            _ => Err(error("unknown or disabled tool")),
        }
    }
}

fn append_context(
    output: &mut String,
    title: &str,
    evidence: io::Result<String>,
) -> io::Result<()> {
    let text = match evidence {
        Ok(text) if text.is_empty() => "(none)".into(),
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::Interrupted => return Err(err),
        Err(err) => format!("Unavailable: {err}"),
    };
    output.push_str(&format!(
        "\n\n{title}\n{}",
        &text[..text.floor_char_boundary(text.len().min(12_000))]
    ));
    Ok(())
}

fn diff_context(
    workspace: &Path,
    path: &Path,
    deadline: Instant,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    let path = path.strip_prefix(workspace).map_err(io::Error::other)?;
    let git = patch::git(workspace)?;
    let mut command = Command::new(git);
    command
        .current_dir(workspace)
        .env_clear()
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "HEAD",
            "--",
        ])
        .arg(if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        });
    scheduler::checked_cancelled(
        &mut command,
        deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(5)),
        cancel,
    )
}

pub(super) fn process_read_specs() -> Vec<Value> {
    vec![
        json!({"name":"list_processes","description":"List managed processes in the workspace.","parameters":{"type":"object","properties":{}}}),
        json!({"name":"poll_process","description":"Inspect a managed process and read its latest output.","parameters":{"type":"object","properties":{"process_id":{"type":"string"}},"required":["process_id"]}}),
    ]
}

#[cfg(windows)]
pub fn sandbox_status(
    workspace: &Path,
    writable: bool,
    _network: bool,
) -> (&'static str, &'static str, String) {
    match crate::sandbox::probe(workspace, writable, false) {
        Ok(detail) => (
            crate::sandbox::platform(),
            if detail.starts_with("Windows Developer") {
                "Native"
            } else {
                "AppContainer"
            },
            detail,
        ),
        Err(error) => (crate::sandbox::platform(), "Unavailable", error.to_string()),
    }
}
