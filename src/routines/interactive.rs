use super::*;
use crate::{
    cancellation::Cancellation,
    ollama::ToolResult,
    turn::{Approval, ToolUi, UserWait},
};
use std::{cell::RefCell, time::Instant};

pub struct InteractiveTools<'a> {
    workspace: PathBuf,
    session: String,
    task: Task,
    deadline: Instant,
    waiting: &'a UserWait,
    system: String,
    mcp: RefCell<extensions::Mcp>,
    plan: bool,
    network: bool,
    approvals: RefCell<std::collections::HashSet<String>>,
    hooks: extensions::ToolHooks,
    recovery: RefCell<crate::recovery::Turn>,
}

fn approval_title(name: &str, label: &str) -> String {
    match name {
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
        if plan {
            groups.retain(|group| matches!(group.as_str(), "read" | "web"));
        }
        if ui.options.sandbox_read_only {
            groups.retain(|group| group != "edit");
        }
        if !groups.iter().any(|group| group == "read") {
            groups.push("read".into());
        }
        let (timeout, waiting) = timeout;
        let timeout = timeout.unwrap_or(3600);
        let deadline = Instant::now() + Duration::from_secs(timeout.into());
        let mut servers = ui.options.mcp.clone().unwrap_or_default();
        if ui.options.mcp.is_none() && ui.ask.is_some() && !plan {
            servers.push("*".into());
        }
        let task = Task {
            tools: groups,
            provider: provider.into(),
            model: model.into(),
            timeout,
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
                match extensions::Mcp::open_interactive(&task, &workspace, deadline, &notice) {
                    Ok(mcp) => mcp,
                    Err(err) => {
                        notice(format!("MCP unavailable: {err}"));
                        extensions::Mcp::default()
                    }
                }
            } else {
                extensions::Mcp::open(&task, &workspace, deadline)?
            }
        };
        let skills = extensions::skill_prompt(task.skills.as_deref(), true)?;
        let context = if plan {
            String::new()
        } else {
            crate::mcp::prompt_hooks(&workspace, session, prompt, |text| {
                (ui.activity)(json!({"activity":"notice", "text":text}));
            })?
        };
        let system = format!(
            "Workspace: {}. Mode: {}. {}{}{}",
            workspace.display(),
            ui.mode,
            crate::user_shell::GUIDANCE,
            context,
            skills
        );
        let recovery = RefCell::new(crate::recovery::Turn::new(&workspace, session)?);
        Ok(Self {
            workspace,
            recovery,
            session: session.into(),
            task,
            deadline,
            waiting,
            system,
            mcp: RefCell::new(mcp),
            plan,
            network: !crate::config::Config::load()?.isolate_network(),
            approvals: RefCell::default(),
            hooks: if plan {
                extensions::ToolHooks::default()
            } else {
                extensions::ToolHooks::load()?
            },
        })
    }

    fn deadline(&self) -> Instant {
        self.deadline + self.waiting.elapsed()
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
            specs.push(json!({"name":"edit_file","description":"Replace an exact text match in a workspace file.",
                "parameters":{"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["path","old_string","new_string"]}}));
            specs.push(json!({"name":"edit_files","description":"Validate and apply a batch of exact-text edits, rolling back changes on failure.",
                "parameters":{"type":"object","properties":{"edits":{"type":"array","maxItems":50,"items":{"type":"object","properties":{
                    "path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}
                },"required":["path","old_string","new_string"]}}},"required":["edits"]}}));
        }
        specs.extend([
            json!({"name":"list_dir","description":"List directory entries in the workspace.","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}),
            json!({"name":"glob","description":"Find workspace files by path pattern.","parameters":{"type":"object","properties":{"path":{"type":"string"},"pattern":{"type":"string"}},"required":["pattern"]}}),
            json!({"name":"search_text","description":"Find regular expression matches in workspace files.","parameters":{"type":"object","properties":{"path":{"type":"string"},"pattern":{"type":"string"}},"required":["pattern"]}}),
            json!({"name":"read_image","description":"Read a workspace PNG, JPEG, GIF or WebP for vision.","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}),
            json!({"name":"plan","description":"Manage the durable plan for this session. Action set takes an objective and steps. Action status takes a 1-based index and a status. Action clear removes the plan.","parameters":{
                "type":"object","properties":{"action":{"type":"string","enum":["set","status","clear"]},"objective":{"type":"string"},"steps":{"type":"array","items":{"type":"object","properties":{"text":{"type":"string"},"status":{"type":"string"},"verification":{"type":"string"}},"required":["text"]}},"index":{"type":"integer"},"status":{"type":"string"},"notes":{"type":"string"}},"required":["action"]}}),
        ]);
        if self.task.tools.iter().any(|group| group == "edit") {
            specs.push(json!({"name":"remember","description":"Save a short project fact for future sessions.","parameters":{"type":"object","properties":{"fact":{"type":"string"},"replaces":{"type":"integer"}},"required":["fact"]}}));
        }
        specs.extend(language_tools::specs());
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
            specs.push(json!({"name":"ask_user",
                "description":"Ask the user to choose an answer when a requirement is missing.",
                "parameters":{"type":"object","properties":{
                    "question":{"type":"string"},
                    "options":{"type":"array","items":{"type":"string"},"minItems":2,"maxItems":5}},
                    "required":["question","options"]}}));
        }
        specs
    }

    pub fn display_tool(&self, name: &str) -> String {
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

    pub fn call(
        &self,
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
            let question = args["question"].as_str().unwrap_or_default().trim();
            let choices = args["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|choice| !choice.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if question.is_empty() || !(2..=5).contains(&choices.len()) {
                return Ok(failure("A question and two to five options are required."));
            }
            return match ui.ask {
                Some(ask) => Ok(ToolResult {
                    output: ask(question, choices, true)?
                        .unwrap_or_else(|| "Question dismissed.".into()),
                    error: false,
                    image: None,
                }),
                None => Ok(failure("No interactive user is available.")),
            };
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
        if requested.is_some() && (name != "run_command" || args["execution"] == "background") {
            return Ok(failure(
                "Escalation is available for foreground commands only.",
            ));
        }
        if requested.is_some() && !self.task.tools.iter().any(|group| group == "commands") {
            return Ok(failure("Shell commands are disabled."));
        }
        let escalate = requested.is_some() && self.task.access != "full-access";
        let key = if edit { "session_edits" } else { name };
        let needs_approval = escalate
            || (!self.approvals.borrow().contains(key)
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
        if needs_approval {
            let Some(approve) = ui.approve else {
                return Ok(failure("This action requires interactive approval."));
            };
            let display_name = self.display_tool(name);
            let label = crate::tool_cards::label(&display_name, args, &self.workspace);
            let title = crate::tui::safe_paste(&if escalate {
                format!("Run outside the sandbox: {label}")
            } else {
                approval_title(&display_name, &label)
            });
            match approve(Approval {
                title,
                reason: crate::terminal_text(requested.unwrap_or_default()),
                tool: if escalate {
                    "request_full_access"
                } else {
                    name
                }
                .into(),
                choices: if escalate {
                    vec![
                        ("yes".into(), "Run once".into()),
                        ("no".into(), "Cancel".into()),
                    ]
                } else {
                    approval_choices(edit)
                },
            })?
            .as_deref()
            {
                Some("once" | "allow" | "yes") => {}
                Some("always") if !escalate => {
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
        let pending =
            match self
                .recovery
                .borrow()
                .snapshot(&self.workspace, name, args, self.deadline())
            {
                Ok(pending) => pending,
                Err(err) => return Ok(failure(&err.to_string())),
            };
        let mut result = if name == "read_attachment" {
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
            native_tools::Tools::with_deadline(task, &self.workspace, self.deadline(), self.network)
                .call_cancellable(name, args, cancel, Some(stream))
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
        assert_eq!(approval_choices(true)[1].1, "allow edits for this session");
        assert_eq!(
            approval_choices(false)[1].1,
            "yes, and don't ask again for this tool"
        );
    }
}
