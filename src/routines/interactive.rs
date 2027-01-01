use super::*;
use crate::{
    cancellation::Cancellation,
    providers::ToolResult,
    turn::{Approval, ToolUi, UserWait},
};
use std::{cell::RefCell, time::Instant};

pub struct InteractiveTools<'a> {
    workspace: PathBuf,
    session: String,
    task: Task,
    deadline: Option<Instant>,
    waiting: &'a UserWait,
    system: String,
    skills: extensions::Skills,
    mcp: RefCell<extensions::Mcp>,
    plan: bool,
    network: bool,
    default_catalog: bool,
    search_available: bool,
    approvals: RefCell<std::collections::HashSet<String>>,
    hooks: extensions::ToolHooks,
    recovery: RefCell<crate::recovery::Turn>,
}

fn approval_title(name: &str, label: &str) -> String {
    match name {
        "apply_patch" => label.to_owned(),
        "run_command" => format!("run {label}"),
        "request_full_access" => "allow full host access for this response".into(),
        _ if label.is_empty()
            || label == name
            || (name.starts_with("mcp__")
                && label
                    .replace("__", "_")
                    .eq_ignore_ascii_case(&name.replace("__", "_"))) =>
        {
            name.into()
        }
        _ => format!("{name} {label}"),
    }
}

fn approval_choices(edit: bool) -> Vec<(String, String)> {
    [
        ("yes", "yes"),
        (
            "always",
            if edit {
                "allow edits for this session"
            } else {
                "yes, and don't ask again for this tool"
            },
        ),
        ("no", "no, stop here"),
    ]
    .into_iter()
    .map(|(key, label)| (key.into(), label.into()))
    .collect()
}

fn requests_delegation(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    lower
        .split(|ch: char| !ch.is_alphabetic())
        .any(|word| matches!(word, "delegate" | "subagent" | "subagents"))
        || [
            "use an agent",
            "use agents",
            "spawn an agent",
            "parallel agents",
            "independent reviewers",
            "use specialists",
            "spawn agents",
            "use a specialist",
            "sub-agent",
        ]
        .iter()
        .any(|phrase| lower.contains(phrase))
}

impl<'a> InteractiveTools<'a> {
    pub fn new(
        workspace: &str,
        provider: &str,
        model: &str,
        timeout: (Option<u32>, &'a UserWait),
        ui: &ToolUi<'_>,
        session: &str,
        prompt: &str,
    ) -> io::Result<Self> {
        let plan = ui.mode == "plan";
        let workspace = Path::new(workspace).canonicalize()?;
        let mut groups = ui
            .options
            .groups
            .clone()
            .unwrap_or_else(|| GROUPS.map(str::to_owned).into());
        // Agent management and delegation are opt-in. The normal chat
        // catalog should not offer a second agent for an ordinary lookup.
        if ui.options.groups.is_none() && !(ui.ask.is_some() && requests_delegation(prompt)) {
            groups.retain(|group| group != "agents");
        }
        if plan {
            groups.retain(|group| matches!(group.as_str(), "read" | "web"));
        }
        if ui.options.sandbox_read_only {
            groups.retain(|group| group != "edit" && group != "mcp");
        }
        if !groups.iter().any(|group| group == "read") {
            groups.push("read".into());
        }
        let (timeout, waiting) = timeout;
        let deadline = timeout.map(|seconds| Instant::now() + Duration::from_secs(seconds.into()));
        let startup_deadline =
            deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        let mut servers = ui.options.mcp.clone().unwrap_or_default();
        if ui.options.mcp.is_none() && ui.ask.is_some() && !plan {
            servers.push("*".into());
        }
        let task = Task {
            tools: groups,
            provider: provider.into(),
            model: model.into(),
            timeout: timeout.unwrap_or(3600),
            access: if ui.full_access && !plan {
                "full-access".into()
            } else {
                "sandboxed".into()
            },
            mcp_servers: servers,
            skills: ui.options.skills.clone(),
            ..Task::default()
        };
        let mcp = if plan {
            extensions::Mcp::default()
        } else {
            if ui.options.mcp.is_none() {
                let notice = |text| (ui.activity)(json!({"activity":"notice", "text":text}));
                match extensions::Mcp::open_interactive(
                    &task,
                    &workspace,
                    startup_deadline,
                    &notice,
                ) {
                    Ok(mcp) => mcp,
                    Err(err) => {
                        notice(format!("MCP unavailable: {err}"));
                        extensions::Mcp::default()
                    }
                }
            } else {
                extensions::Mcp::open(&task, &workspace, startup_deadline)?
            }
        };
        let skills = extensions::Skills::new(task.skills.as_deref(), true)?;
        let context = if plan {
            String::new()
        } else {
            crate::mcp::prompt_hooks(&workspace, session, prompt, |text| {
                (ui.activity)(json!({"activity":"notice", "text":text}));
            })?
        };
        let config = crate::config::Config::load()?;
        let network = !config.isolate_network();
        let full = task.access == "full-access";
        let profile = if full {
            "Full access"
        } else if config.strict() {
            "Strict"
        } else {
            "Developer"
        };
        let mut system = format!(
            "Platform: {}\nWorkspace: {}\nMode: {}\nAccess: {profile}\nTrusted MCP connected: {}",
            std::env::consts::OS,
            workspace.display(),
            ui.mode,
            mcp.connected()
        );
        if task.tools.iter().any(|group| group == "commands") {
            system.push_str(&format!(
                "\nShell: {}\nNetwork: {}",
                if cfg!(windows) && network && !full && task.tools.iter().any(|g| g == "edit") {
                    config
                        .setting("windows_shell")
                        .as_str()
                        .unwrap_or("PowerShell")
                } else if cfg!(windows) {
                    "PowerShell"
                } else {
                    "Unix shell"
                },
                if full || network {
                    "Enabled"
                } else {
                    "Offline"
                }
            ));
            if !full {
                if config.strict() {
                    system.push_str(" Restricted filesystem.");
                } else {
                    system.push_str(crate::sandbox::scope_guidance());
                }
                if !config.strict() && cfg!(unix) && task.tools.iter().any(|g| g == "edit") {
                    system.push_str(" Use installed toolchains, workspace and persistent $TMPDIR for builds and tests.");
                } else if !task.tools.iter().any(|g| g == "edit") {
                    system.push_str(" Workspace read-only.");
                }
                if network && github::executable().is_some() {
                    system.push_str(" GitHub read broker: gh repo view OWNER/REPO or gh pr|issue|run view ID -R OWNER/REPO.");
                }
                if ui.approve.is_some() {
                    system.push_str(" External writes require foreground approval.");
                }
            }
            if ui.approve.is_some() {
                system.push(' ');
                system.push_str(crate::user_shell::GUIDANCE);
            }
        }
        system.push_str(&context);
        system.push_str(&skills.prompt);
        let recovery = RefCell::new(crate::recovery::Turn::new(&workspace, session)?);
        Ok(Self {
            workspace,
            recovery,
            session: session.into(),
            task,
            deadline,
            waiting,
            system,
            skills,
            mcp: RefCell::new(mcp),
            plan,
            network,
            default_catalog: ui.options.groups.is_none(),
            search_available: config.search_tool_available(),
            approvals: RefCell::default(),
            hooks: if plan {
                extensions::ToolHooks::default()
            } else {
                extensions::ToolHooks::load()?
            },
        })
    }

    fn deadline(&self) -> Instant {
        self.deadline.map_or_else(
            || Instant::now() + Duration::from_secs(3600),
            |deadline| deadline + self.waiting.elapsed(),
        )
    }

    pub fn system(&self) -> &str {
        &self.system
    }

    pub fn specs(&self, ask_user: bool) -> Vec<Value> {
        let mut specs = native_tools::Tools::new(&self.task, &self.workspace).specs();
        if !self.task.tools.iter().any(|group| group == "commands") {
            specs.extend(native_tools::process_read_specs());
        }
        if self.task.tools.iter().any(|group| group == "edit") {
            specs.push(json!({"name":"edit_files","description":"Validate and apply a batch of exact-text edits, rolling back changes on failure.",
                "parameters":{"type":"object","properties":{"edits":{"type":"array","maxItems":50,"items":{"type":"object","properties":{
                    "path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}
                },"required":["path","old_string","new_string"]}}},"required":["edits"]}}));
        }
        specs.extend([
            json!({"name":"read_image","description":"Read a workspace PNG, JPEG, GIF or WebP for vision.","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}),
            json!({"name":"plan","description":"Manage the durable plan for this session. Action set takes an objective and steps. Action status takes a 1-based index and a status. Action clear removes the plan.","parameters":{
                "type":"object","properties":{"action":{"type":"string","enum":["set","status","clear"]},"objective":{"type":"string"},"steps":{"type":"array","items":{"type":"object","properties":{"text":{"type":"string"},"status":{"type":"string"},"verification":{"type":"string"}},"required":["text"]}},"index":{"type":"integer"},"status":{"type":"string"},"notes":{"type":"string"}},"required":["action"]}}),
        ]);
        if self.task.tools.iter().any(|group| group == "edit") {
            specs.push(json!({"name":"remember","description":"Save a short project fact for future sessions.","parameters":{"type":"object","properties":{"fact":{"type":"string"},"replaces":{"type":"integer"}},"required":["fact"]}}));
        }
        self.skills.declare(&mut specs);
        if !self.default_catalog || language_tools::available() {
            specs.extend(language_tools::specs());
        }
        if self.default_catalog && !self.search_available {
            specs.retain(|spec| spec["name"] != "web_search");
        }
        if self.task.tools.iter().any(|group| group == "agents") {
            specs.extend([delegation::spec(), delegation::live_spec()]);
        }
        if self.task.tools.iter().any(|group| group == "web") {
            specs.extend(web_tools::specs(self.task.access == "full-access"));
        }
        specs.extend(self.mcp.borrow().specs.iter().cloned());
        specs.push(json!({"name":"read_attachment", "description":"Read an attachment from the current session by ID",
            "parameters":{"type":"object","properties":{"attachment_id":{"type":"string"},"offset":{"type":"integer"},"limit":{"type":"integer"},"encoding":{"type":"string"}},"required":["attachment_id"]}}));
        if ask_user {
            specs.push(crate::questions::spec());
        }
        specs
    }

    pub fn display_tool(&self, name: &str, args: &Value) -> String {
        if name == "mcp_invoke" {
            return format!("mcp__{}", args["id"].as_str().unwrap_or("unknown"));
        }
        if name == "mcp_search" {
            return name.to_owned();
        }
        if let Some((server, tool)) = self
            .mcp
            .borrow()
            .specs
            .iter()
            .find(|spec| spec["name"] == name)
            .and_then(|spec| spec["description"].as_str())
            .and_then(|description| description.split_once(": "))
            .and_then(|(label, _)| label.split_once('/'))
        {
            format!("mcp__{server}__{tool}")
        } else {
            name.to_owned()
        }
    }

    // A batch is an optimization for native read-only tools. Any policy
    // requiring callbacks, hooks or mutable state takes the ordinary path.
    pub fn parallel_reads(
        &self,
        calls: &[(String, Value)],
        ui: &ToolUi<'_>,
        cancel: Option<&Cancellation>,
        announce: impl FnOnce(),
    ) -> io::Result<Option<Vec<ToolResult>>> {
        if !crate::config::Config::load()?
            .setting("permissions")
            .is_null()
            || calls.len() < 2
            || ui.mode == "manual"
            || !self.hooks.is_empty()
            || !self.task.tools.iter().any(|g| g == "read")
            || calls.iter().any(|(name, _)| {
                !matches!(name.as_str(), "read_file" | "search_text" | "glob")
                    || self
                        .mcp
                        .borrow()
                        .specs
                        .iter()
                        .any(|s| s["name"] == name.as_str())
            })
        {
            return Ok(None);
        }
        announce();
        let tools = native_tools::Tools::with_deadline(
            &self.task,
            &self.workspace,
            self.deadline(),
            self.network,
        );
        let mut results = Vec::with_capacity(calls.len());
        // Bound simultaneous filesystem scans even for very large batches.
        for group in calls.chunks(4) {
            if let Some(cancel) = cancel {
                cancel.check()?;
            }
            std::thread::scope(|scope| -> io::Result<()> {
                let jobs = group
                    .iter()
                    .map(|(name, args)| {
                        scope.spawn(|| tools.call_cancellable(name, args, cancel, None))
                    })
                    .collect::<Vec<_>>();
                for job in jobs {
                    results.push(job.join().map_err(|_| error("native read worker failed"))?);
                }
                Ok(())
            })?;
        }
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        Ok(Some(results))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn call(
        &self,
        id: &str,
        name: &str,
        args: &Value,
        ui: &ToolUi<'_>,
        cancel: Option<&Cancellation>,
        stream: &dyn Fn(&str),
        change: &mut crate::recovery::ObserveChange<'_>,
    ) -> io::Result<ToolResult> {
        let mutation = matches!(
            name,
            "run_command"
                | "write_file"
                | "edit_file"
                | "edit_files"
                | "apply_patch"
                | "start_process"
                | "stop_process"
                | "write_stdin"
                | "ask_agent"
                | "delegate_tasks"
                | "manage_agent"
                | "remember"
                | "http_request"
                | "browser_inspect"
                | "browser_interact"
                | "browser_screenshot"
        ) || name.starts_with("mcp_")
            || matches!(
                name,
                "list_mcp_resources" | "list_mcp_resource_templates" | "read_mcp_resource"
            );
        let failure = |output: &str| ToolResult {
            output: output.into(),
            error: true,
            image: None,
        };
        if name == "ask_user" {
            return crate::questions::call(args, ui.ask);
        }
        if ui.options.sandbox_read_only
            && matches!(name, "write_stdin" | "stop_process" | "browser_screenshot")
        {
            return Ok(failure(
                "Existing processes cannot be modified in read-only mode.",
            ));
        }
        if self.plan && mutation {
            return Ok(failure("Plan mode is read-only."));
        }
        let edit = matches!(
            name,
            "write_file" | "edit_file" | "edit_files" | "apply_patch"
        );
        let requested = if matches!(name, "run_command" | "start_process") {
            match crate::sandbox::escalation(args) {
                Ok(reason) => reason,
                Err(err) => return Ok(failure(&err.to_string())),
            }
        } else {
            None
        };
        let requested = if requested.is_none()
            && !(cfg!(windows) && self.network)
            && name == "run_command"
            && ui.approve.is_some()
            && !ui.options.sandbox_read_only
            && self.task.access != "full-access"
            && args["execution"] != "background"
            && self.task.tools.iter().any(|t| t == "edit")
            && permissions::external_write(
                &self.workspace,
                args["command"].as_str().unwrap_or_default(),
            )? {
            Some(
                "This command targets a path outside the workspace and will run with host permissions.",
            )
        } else {
            requested
        };
        if requested.is_some() && ui.options.sandbox_read_only {
            return Ok(failure("Host escalation is unavailable in read-only mode."));
        }
        if requested.is_some() && (name != "run_command" || args["execution"] == "background") {
            return Ok(failure(
                "Escalation is available for foreground commands only.",
            ));
        }
        if requested.is_some() && !self.task.tools.iter().any(|group| group == "commands") {
            return Ok(failure("Shell commands are disabled."));
        }
        let escalate = requested.is_some() && self.task.access != "full-access";
        let display_name = self.display_tool(name, args);
        use permissions::Decision;
        if ui.options.sandbox_read_only
            && (name.starts_with("mcp_")
                || name.ends_with("mcp_resource")
                || name.starts_with("list_mcp_"))
        {
            return Ok(failure(
                "Native MCP invocation is disabled in read-only mode.",
            ));
        }
        let policy_config = crate::config::Config::load()?;
        let decision = permissions::check_config(
            &policy_config,
            &self.workspace,
            &self.task,
            &self.session,
            &display_name,
            args,
        )?;
        if decision == Decision::Deny {
            return Ok(failure("Denied by user permission policy."));
        }
        // A session approval for one catalog tool must never authorize the dispatcher.
        let native_command = cfg!(windows)
            && !escalate
            && self.network
            && !policy_config.isolate_network()
            && matches!(name, "run_command" | "start_process")
            && self.task.access != "full-access"
            && self.task.tools.iter().any(|g| g == "edit");
        let operation_key = if (decision == Decision::ConfirmCommand && !escalate) || native_command
        {
            Some(permissions::command_key(
                &policy_config,
                &self.workspace,
                &self.task,
                &self.session,
                name,
                args,
            )?)
        } else {
            None
        };
        let command_key = operation_key.as_deref().filter(|_| {
            decision == Decision::ConfirmCommand
                || (native_command && ui.mode == "manual" && decision == Decision::Default)
        });
        let key = if let Some(key) = command_key {
            key
        } else if edit {
            "session_edits"
        } else if name == "mcp_invoke" {
            &display_name
        } else {
            name
        };
        let needs_approval = escalate
            || decision == Decision::Ask
            || (command_key.is_some() && !self.approvals.borrow().contains(key))
            || (!(native_command && decision == Decision::Allow)
                && !self.approvals.borrow().contains(key)
                && match ui.mode {
                    "manual" => ui.approve.is_some() || mutation,
                    "accept" => {
                        mutation
                            && !matches!(
                                name,
                                "run_command" | "start_process" | "stop_process" | "write_stdin"
                            )
                    }
                    _ => false,
                });
        let mut reviewed = None;
        let mut edit_review = None;
        if needs_approval {
            let Some(approve) = ui.approve else {
                return Ok(failure("This action requires interactive approval."));
            };
            let details = if name == "mcp_invoke" {
                &args["arguments"]
            } else {
                args
            };
            let label = crate::tool_cards::label(&display_name, details, &self.workspace);
            let title = crate::tui::safe_paste(&if escalate {
                format!("Run outside the sandbox: {label}")
            } else {
                approval_title(&display_name, &label)
            });
            if edit {
                let changes = if name == "apply_patch" {
                    let diff = match native_tools::preview_patch(
                        &self.workspace,
                        args["patch"].as_str().unwrap_or_default(),
                        self.deadline(),
                        cancel,
                    ) {
                        Ok(diff) => diff,
                        Err(err) => return Ok(failure(&err.to_string())),
                    };
                    // Execute the same unified hunks that were displayed for review.
                    reviewed = Some(json!({"patch": &diff}));
                    crate::tool_cards::patch_changes(&diff, &label)
                } else {
                    let (review, changes) = match native_tools::preview_edit(
                        &self.workspace,
                        name,
                        args,
                        self.task.access == "full-access",
                        || cancel.map_or(Ok(()), |token| token.check()),
                    ) {
                        Ok(preview) => preview,
                        Err(err) => return Ok(failure(&err.to_string())),
                    };
                    edit_review = Some(review);
                    changes
                };
                (ui.activity)(json!({
                    "activity": "waiting", "id": id, "name": name, "changes": changes
                }));
            }
            let reason = requested.unwrap_or_default().to_owned();
            #[cfg(windows)]
            let reason = if native_command {
                let cwd = self
                    .workspace
                    .join(args["workdir"].as_str().unwrap_or("."))
                    .canonicalize()?;
                let operation = if args["arguments"].is_null() {
                    format!(
                        "{}: {}",
                        policy_config
                            .setting("windows_shell")
                            .as_str()
                            .unwrap_or("PowerShell"),
                        args["command"]
                    )
                } else {
                    format!(
                        "Direct: {} arguments: {}",
                        args["command"], args["arguments"]
                    )
                };
                format!(
                    "Native Developer cannot verify all effects. Runs as your user with access outside the workspace.\nDirectory: {}\n{operation}",
                    cwd.display()
                )
            } else {
                reason
            };
            match approve(Approval {
                title,
                reason: crate::terminal_text(&reason),
                tool: if escalate {
                    "request_full_access"
                } else if name == "mcp_invoke" || command_key.is_some() {
                    key
                } else {
                    name
                }
                .into(),
                choices: if escalate || decision == Decision::Ask {
                    vec![
                        ("yes".into(), "Run once".into()),
                        ("no".into(), "Cancel".into()),
                    ]
                } else {
                    if command_key.is_some() {
                        vec![
                            ("yes".into(), "Run once".into()),
                            (
                                "always".into(),
                                "Allow this exact command for this session".into(),
                            ),
                            (
                                "remember".into(),
                                "Always allow this exact command in this workspace".into(),
                            ),
                            ("no".into(), "Cancel".into()),
                        ]
                    } else {
                        approval_choices(edit)
                    }
                },
            })?
            .as_deref()
            {
                Some("once" | "allow" | "yes") => {}
                Some("remember") if command_key.is_some() => permissions::remember(key)?,
                Some("always") if !escalate && decision != Decision::Ask => {
                    self.approvals.borrow_mut().insert(key.into());
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        crate::turn::ApprovalDenied,
                    ));
                }
            }
        }
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        if escalate && args["sandbox_permissions"] != "require_escalated" {
            let mut approved = args.clone();
            approved["sandbox_permissions"] = json!("require_escalated");
            approved["justification"] = json!(requested);
            reviewed = Some(approved);
        }
        let args = reviewed.as_ref().unwrap_or(args);
        if matches!(name, "plan" | "remember") {
            let result = if name == "plan" {
                crate::plans::apply(&self.workspace, &self.session, args)
            } else if !self.task.tools.iter().any(|group| group == "edit") {
                Err(error("tool is disabled"))
            } else if let Some(fact) = args["fact"].as_str() {
                crate::memory::edit(
                    &self.workspace,
                    match args["replaces"].as_u64() {
                        Some(id) => crate::memory::Edit::Change(id, fact),
                        None => crate::memory::Edit::Add(fact),
                    },
                )
            } else {
                Err(error("a project fact is required"))
            };
            return Ok(match result {
                Ok(output) => ToolResult {
                    output,
                    error: false,
                    image: None,
                },
                Err(err) => failure(&err.to_string()),
            });
        }
        if let Err(err) = self.hooks.run(
            "before_tool",
            name,
            &self.workspace,
            false,
            self.deadline(),
            cancel,
        ) {
            if err.kind() == io::ErrorKind::Interrupted {
                return Err(err);
            }
            return Ok(failure(&err.to_string()));
        }
        if let Some(review) = edit_review
            && let Err(err) = review.verify(&self.workspace, self.task.access == "full-access")
        {
            return Ok(failure(&err.to_string()));
        }
        let pending =
            match self
                .recovery
                .borrow()
                .snapshot(&self.workspace, name, args, self.deadline())
            {
                Ok(pending) => pending,
                Err(err) => return Ok(failure(&err.to_string())),
            };
        let mut result = if name == "load_skill" {
            self.skills.load(args)
        } else if name == "read_attachment" {
            crate::attachments::read(args, ui.files)?
        } else if matches!(name, "delegate_tasks" | "manage_agent") {
            let call = if name == "manage_agent" {
                delegation::live_call
            } else {
                delegation::call
            };
            match call(
                &self.workspace,
                &self.session,
                &self.task,
                args,
                self.deadline(),
                cancel,
            ) {
                Ok(output) => ToolResult {
                    output,
                    error: false,
                    image: None,
                },
                Err(err) if err.kind() == io::ErrorKind::Interrupted => return Err(err),
                Err(err) => failure(&err.to_string()),
            }
        } else if matches!(name, "language_diagnostics" | "symbol_info") {
            match language_tools::call(name, args, &self.workspace, self.deadline(), cancel) {
                Ok(output) => ToolResult {
                    output,
                    error: false,
                    image: None,
                },
                Err(err) => failure(&err.to_string()),
            }
        } else if matches!(
            name,
            "web_fetch"
                | "http_request"
                | "browser_inspect"
                | "browser_interact"
                | "browser_screenshot"
        ) {
            match web_tools::call(
                name,
                args,
                &self.workspace,
                self.task.access == "full-access",
                self.deadline(),
            ) {
                Ok(output) => ToolResult {
                    output,
                    error: false,
                    image: None,
                },
                Err(err) => failure(&err.to_string()),
            }
        } else if let Some(result) = self.mcp.borrow_mut().call(name, args, self.deadline()) {
            result
        } else {
            let escalated;
            let task = if escalate {
                escalated = Task {
                    access: "full-access".into(),
                    ..self.task.clone()
                };
                &escalated
            } else {
                &self.task
            };
            let tools = native_tools::Tools::with_deadline(
                task,
                &self.workspace,
                self.deadline(),
                self.network,
            )
            .reviewed(&self.session);
            #[cfg(windows)]
            let tools = tools.with_operation(operation_key.as_deref());
            tools.call_cancellable(name, args, cancel, Some(stream))
        };
        if let Some(pending) = pending
            && let Err(err) = self
                .recovery
                .borrow_mut()
                .finish(&self.workspace, pending, change)
        {
            result
                .output
                .push_str(&format!("\nRecovery journal could not be written: {err}"));
            result.error = true;
        }
        if let Err(err) = self.hooks.run(
            "after_tool",
            name,
            &self.workspace,
            result.error,
            self.deadline(),
            cancel,
        ) {
            if err.kind() == io::ErrorKind::Interrupted {
                return Err(err);
            }
            result.output.push_str(&format!("\n{err}"));
            result.error = true;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::{approval_choices, approval_title};

    #[test]
    fn normal_implementation_does_not_request_a_specialist() {
        assert!(!super::requests_delegation(
            "Add a themed indicator to the right of my bar."
        ));
        assert!(super::requests_delegation(
            "Delegate the review to two subagents."
        ));
        assert!(super::requests_delegation(
            "Have independent reviewers check these changes."
        ));
    }

    #[test]
    fn permission_titles_and_edit_choice_match_the_terminal_reference() {
        assert_eq!(
            approval_title("run_command", "printf hello"),
            "run printf hello"
        );
        assert_eq!(
            approval_title("edit_file", "src/main.rs"),
            "edit_file src/main.rs"
        );
        assert_eq!(
            approval_title("mcp__calendar__events", "mcp__calendar__events"),
            "mcp__calendar__events"
        );
        assert_eq!(approval_title("apply_patch", "a, b"), "a, b");
        assert_eq!(approval_choices(true)[1].1, "allow edits for this session");
        assert_eq!(
            approval_choices(false)[1].1,
            "yes, and don't ask again for this tool"
        );
    }
}
