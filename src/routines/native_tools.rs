use super::*;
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

pub fn sandbox_status() -> (&'static str, &'static str, String) {
    let runtime = crate::sandbox::platform();
    let result = (|| {
        let temp = std::env::temp_dir()
            .canonicalize()?
            .join(format!("eirene-probe-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&temp)?;
        let result = crate::sandbox::shell(&temp, ":", false, false)
            .and_then(|mut probe| scheduler::checked(&mut probe, Duration::from_secs(8)));
        let _ = fs::remove_dir(&temp);
        result
    })();
    match result {
        Ok(_) => (runtime, "Ready", "Kernel isolation is available.".into()),
        Err(err) => (
            runtime,
            "Unavailable",
            format!("{err}\nIsolated commands require a working platform sandbox."),
        ),
    }
}

pub struct Tools<'a> {
    workspace: &'a Path,
    task: &'a Task,
    deadline: Instant,
    network: bool,
}

impl<'a> Tools<'a> {
    pub fn new(task: &'a Task, workspace: &'a Path) -> Self {
        Self {
            workspace,
            task,
            deadline: Instant::now() + Duration::from_secs(task.timeout.into()),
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
            spec("read_file", "Read a UTF-8 workspace file.", &["path"]),
            spec(
                "list_files",
                "List the entries in the workspace or a subdirectory.",
                &["path"],
            ),
        ];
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
        if self.allowed("edit") {
            specs.push(spec(
                "apply_patch",
                "Apply a Git-style unified diff to workspace files.",
                &["patch"],
            ));
            specs.push(spec(
                "write_file",
                "Create or replace a UTF-8 file.",
                &["path", "content"],
            ));
        }
        if self.allowed("commands") {
            specs.extend(process_read_specs());
            specs.extend([
                json!({"name":"start_process","description":"Start a managed background shell command. Enable interactive to send input later with write_stdin.",
                    "parameters":{"type":"object","properties":{"command":{"type":"string"},"interactive":{"type":"boolean"}},"required":["command"]}}),
                spec("write_stdin", "Queue text for a running interactive process. Include a newline when required by the program.", &["process_id", "input"]),
                spec("stop_process", "Stop a managed process.", &["process_id"]),
            ]);
            specs.push(crate::sandbox::command_spec());
        }
        if self.allowed("web") {
            specs.push(spec(
                "web_search",
                "Search the web using the configured Tavily account.",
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

    pub fn call(&self, name: &str, params: &Value) -> crate::ollama::ToolResult {
        self.call_cancellable(name, params, None, None)
    }

    pub(super) fn call_cancellable(
        &self,
        name: &str,
        params: &Value,
        cancel: Option<&crate::cancellation::Cancellation>,
        stream: Option<&dyn Fn(&str)>,
    ) -> crate::ollama::ToolResult {
        if name == "read_image" {
            return match self.image(params["path"].as_str().unwrap_or_default()) {
                Ok(image) => crate::ollama::ToolResult {
                    error: false,
                    image: Some(image),
                    output: "Loaded workspace image.".into(),
                },
                Err(err) => crate::ollama::ToolResult {
                    error: true,
                    image: None,
                    output: err.to_string(),
                },
            };
        }
        let result = self.run(name, params, cancel, stream);
        crate::ollama::ToolResult {
            error: result.is_err(),
            image: None,
            output: result.unwrap_or_else(|err| err.to_string()),
        }
    }

    fn image(&self, path: &str) -> io::Result<Value> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use std::io::Read;
        let path = if self.task.access == "full-access" {
            self.workspace.join(path).canonicalize()?
        } else {
            crate::workspace_path::resolve(self.workspace, path, false)?
        };
        let kind = match path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => return Err(error("image must be PNG, JPEG, GIF or WebP")),
        };
        let file = if self.task.access == "full-access" {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?
        } else {
            open_workspace_path(self.workspace, &path)?
        };
        if !file.metadata()?.is_file() {
            return Err(error("expected a regular image file"));
        }
        let mut bytes = Vec::new();
        file.take(10_000_001).read_to_end(&mut bytes)?;
        if bytes.len() > 10_000_000 {
            return Err(error("image exceeds 10 MB"));
        }
        Ok(json!({"mime_type":kind,"data":STANDARD.encode(bytes)}))
    }

    fn run(
        &self,
        name: &str,
        params: &Value,
        cancel: Option<&crate::cancellation::Cancellation>,
        stream: Option<&dyn Fn(&str)>,
    ) -> io::Result<String> {
        use std::io::Read;
        let arg = |name: &str| {
            params[name]
                .as_str()
                .ok_or_else(|| error(format!("expected {name}")))
        };
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(error("routine attempt timed out"));
        }
        let full = self.task.access == "full-access";
        match name {
            "read_file" => {
                let path = if full {
                    self.workspace.join(arg("path")?).canonicalize()?
                } else {
                    crate::workspace_path::resolve(self.workspace, arg("path")?, false)?
                };
                if !path.is_file() {
                    return Err(error("expected a regular file"));
                }
                // Nonblocking open also avoids waiting on a FIFO if it replaced the path.
                use std::os::unix::fs::OpenOptionsExt;
                let file = if full {
                    fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(&path)?
                } else {
                    open_workspace_path(self.workspace, &path)?
                };
                if !file.metadata()?.is_file() {
                    return Err(error("expected a regular file"));
                }
                let mut contents = Vec::new();
                file.take(128 * 1024).read_to_end(&mut contents)?;
                let text = String::from_utf8_lossy(&contents);
                if params.get("offset").is_none()
                    && params.get("limit").is_none()
                    && params.get("tail").is_none()
                    && params.get("pattern").is_none()
                {
                    return Ok(text.into_owned());
                }
                let lines = text.lines().collect::<Vec<_>>();
                let limit = params["limit"].as_u64().unwrap_or(200).clamp(1, 2000) as usize;
                let offset = if params["tail"] == true {
                    lines.len().saturating_sub(limit)
                } else {
                    params["offset"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(lines.len() as u64) as usize
                };
                let pattern = params["pattern"]
                    .as_str()
                    .map(regex::Regex::new)
                    .transpose()
                    .map_err(io::Error::other)?;
                Ok(lines
                    .iter()
                    .enumerate()
                    .skip(offset)
                    .filter(|(_, line)| pattern.as_ref().is_none_or(|re| re.is_match(line)))
                    .take(limit)
                    .map(|(line, text)| format!("{}: {text}", line + 1))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "glob" | "search_text" | "workspace_context" => {
                let base = self
                    .workspace
                    .join(params["path"].as_str().unwrap_or("."))
                    .canonicalize()?;
                if !full && !base.starts_with(self.workspace) {
                    return Err(error("path is outside the workspace"));
                }
                let context = name == "workspace_context";
                let snippets = search_paths(
                    self.workspace,
                    &base,
                    name == "glob",
                    arg("pattern")?,
                    context.then(|| params["context_lines"].as_u64().unwrap_or(2).min(8) as usize),
                    cancel,
                )?;
                if !context {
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
                    let evidence = diff_context(self.workspace, &base, self.deadline, cancel);
                    append_context(&mut output, "Git diff against HEAD", evidence)?;
                }
                Ok(output)
            }
            "list_files" | "list_dir" => {
                let folder = self
                    .workspace
                    .join(params["path"].as_str().unwrap_or("."))
                    .canonicalize()?;
                if !full && !folder.starts_with(self.workspace) {
                    return Err(error("path is outside the workspace"));
                }
                let mut names = fs::read_dir(folder)?
                    .take(1000)
                    .map(|entry| {
                        entry.map(|entry| entry.file_name().to_string_lossy().into_owned())
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                names.sort();
                Ok(names.join("\n"))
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
                apply_patch(self.workspace, arg("patch")?, remaining, cancel)
            }
            "stop_process" if self.allowed("commands") => {
                crate::process_menu::stop(arg("process_id")?, Some(self.workspace))?;
                Ok("Stop requested.".into())
            }
            "edit_files" if self.allowed("edit") => apply_batch(self.workspace, params, cancel),
            "write_file" | "edit_file" if self.allowed("edit") => {
                let path = if full {
                    let path = self.workspace.join(arg("path")?);
                    if path.exists() {
                        path.canonicalize()?
                    } else {
                        path.parent()
                            .ok_or_else(|| error("invalid file path"))?
                            .canonicalize()?
                            .join(path.file_name().ok_or_else(|| error("invalid file name"))?)
                    }
                } else {
                    crate::workspace_path::resolve(self.workspace, arg("path")?, true)?
                };
                if !full {
                    crate::sandbox::check_write(self.workspace, &path)?;
                }
                let parent = path.parent().ok_or_else(|| error("invalid file path"))?;
                let directory = if full {
                    File::open(parent)?
                } else {
                    open_workspace_path(self.workspace, parent)?
                };
                let bytes = if name == "write_file" {
                    arg("content")?.as_bytes().to_vec()
                } else {
                    let old = arg("old_string")?;
                    if old.is_empty() {
                        return Err(error("old_string must not be empty"));
                    }
                    let bytes = read_at(&directory, path.file_name().unwrap(), 4 * 1024 * 1024)?;
                    let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
                    let count = text.matches(old).count();
                    let all = params["replace_all"] == true;
                    if count == 0 || (count > 1 && !all) {
                        return Err(error(
                            "old_string must match exactly once unless replace_all is set",
                        ));
                    }
                    if all {
                        text.replace(old, arg("new_string")?).into_bytes()
                    } else {
                        text.replacen(old, arg("new_string")?, 1).into_bytes()
                    }
                };
                write_at(&directory, path.file_name().unwrap(), &bytes)?;
                Ok(format!(
                    "Updated {}",
                    path.strip_prefix(self.workspace).unwrap_or(&path).display()
                ))
            }
            "run_command" | "start_process" => {
                if !self.allowed("commands") {
                    return Err(error("tool is disabled"));
                }
                if crate::sandbox::escalation(params)?.is_some() && !full {
                    return Err(error("sandbox escalation requires interactive approval"));
                }
                let script = arg("command")?;
                let mut command = if full {
                    let mut command = Command::new("/bin/sh");
                    command.current_dir(self.workspace).args(["-c", script]);
                    command
                } else {
                    crate::sandbox::shell(
                        self.workspace,
                        script,
                        self.allowed("edit"),
                        self.network,
                    )?
                };
                let remaining = remaining.min(Duration::from_secs(
                    params["timeout"].as_u64().unwrap_or(300).clamp(1, 3600),
                ));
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
                scheduler::checked_streaming(&mut command, remaining, cancel, stream)
            }
            _ => Err(error("unknown or disabled tool")),
        }
    }
}

fn patch_command(
    workspace: &Path,
    patch: &str,
    args: &[&str],
    remaining: Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    if patch.is_empty() || patch.len() > 4 * 1024 * 1024 {
        return Err(error("patch must contain up to 4 MiB of unified diff text"));
    }
    let git = scheduler::find("git").ok_or_else(|| error("apply_patch requires Git"))?;
    // Treat the workspace as the root even when it sits inside another repository.
    let mut command = Command::new(git);
    command
        .current_dir(workspace)
        .env_clear()
        .env("GIT_DIR", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["apply", "--whitespace=nowarn"])
        .args(args)
        .arg("-");
    let input = extensions::private_input(patch.as_bytes())?;
    let output =
        scheduler::capture_limited(&mut command, remaining, input, 256 * 1024, cancel, None)?;
    if !output.status.success() {
        return Err(error(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    if output.stdout.len() == 256 * 1024 {
        return Err(error("patch path listing exceeds the output limit"));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

pub(crate) fn patch_paths(
    workspace: &Path,
    patch: &str,
    remaining: Duration,
) -> io::Result<Vec<String>> {
    for line in patch.lines() {
        if line.starts_with("old mode ")
            || line.starts_with("new mode ")
            || line
                .strip_prefix("new file mode ")
                .is_some_and(|mode| mode != "100644")
            || line
                .strip_prefix("deleted file mode ")
                .is_some_and(|mode| mode != "100644")
            || line == "GIT binary patch"
        {
            return Err(error("apply_patch accepts text changes to regular files"));
        }
    }
    let deadline = Instant::now() + remaining;
    let mut paths = std::collections::BTreeSet::new();
    for args in [
        &["--numstat", "-z"][..],
        &["--numstat", "-z", "--reverse"][..],
    ] {
        let stats = patch_command(
            workspace,
            patch,
            args,
            deadline.saturating_duration_since(Instant::now()),
            None,
        )?;
        for row in stats.split_terminator('\0') {
            let path = row
                .splitn(3, '\t')
                .nth(2)
                .ok_or_else(|| error("invalid patch path"))?;
            let relative = Path::new(path);
            if relative
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
                || crate::workspace_path::resolve(workspace, path, true)?
                    != workspace.join(relative)
            {
                return Err(error(format!("invalid or indirect patch path: {path}")));
            }
            crate::sandbox::check_write(workspace, &workspace.join(relative))?;
            match fs::symlink_metadata(workspace.join(relative)) {
                Ok(metadata) if !metadata.is_file() => {
                    return Err(error(format!(
                        "patch path must name a regular file: {path}"
                    )));
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            paths.insert(path.to_owned());
        }
    }
    if paths.is_empty() || paths.len() > 50 {
        return Err(error("patch must affect one to 50 workspace paths"));
    }
    Ok(paths.into_iter().collect())
}

fn apply_patch(
    workspace: &Path,
    patch: &str,
    remaining: Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    let deadline = Instant::now() + remaining;
    let paths = patch_paths(workspace, patch, remaining)?;
    patch_command(
        workspace,
        patch,
        &[],
        deadline.saturating_duration_since(Instant::now()),
        cancel,
    )?;
    Ok(format!("Applied patch to {} paths", paths.len()))
}

struct BatchEdit {
    directory: File,
    before: Vec<u8>,
    after: String,
}

fn apply_batch(
    workspace: &Path,
    args: &Value,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    let edits = args["edits"]
        .as_array()
        .filter(|items| (1..=50).contains(&items.len()))
        .ok_or_else(|| error("edit_files needs one to 50 edits"))?;
    let mut staged = BTreeMap::<PathBuf, BatchEdit>::new();
    for edit in edits {
        let field = |name: &str| {
            edit[name]
                .as_str()
                .ok_or_else(|| error(format!("expected {name}")))
        };
        let path = crate::workspace_path::resolve(workspace, field("path")?, false)?;
        crate::sandbox::check_write(workspace, &path)?;
        if !staged.contains_key(&path) {
            let directory = open_workspace_path(workspace, path.parent().unwrap())?;
            let before = read_at(&directory, path.file_name().unwrap(), 4 * 1024 * 1024)?;
            let after = String::from_utf8(before.clone()).map_err(io::Error::other)?;
            staged.insert(
                path.clone(),
                BatchEdit {
                    directory,
                    before,
                    after,
                },
            );
        }
        let entry = staged.get_mut(&path).unwrap();
        let old = field("old_string")?;
        let all = edit["replace_all"] == true;
        let matches = if old.is_empty() {
            0
        } else {
            entry.after.matches(old).count()
        };
        if matches == 0 || (matches > 1 && !all) {
            return Err(error(format!(
                "{}: old_string must match exactly once unless replace_all is set",
                path.display()
            )));
        }
        let new = field("new_string")?;
        let size = entry
            .after
            .len()
            .saturating_sub(old.len().saturating_mul(if all { matches } else { 1 }))
            .saturating_add(new.len().saturating_mul(if all { matches } else { 1 }));
        if size > 4 * 1024 * 1024 {
            return Err(error("edited file exceeds the size limit"));
        }
        entry.after = if all {
            entry.after.replace(old, new)
        } else {
            entry.after.replacen(old, new, 1)
        };
    }
    if staged
        .values()
        .map(|edit| edit.before.len() + edit.after.len())
        .sum::<usize>()
        > 24 * 1024 * 1024
    {
        return Err(error("batch edits exceed the size limit"));
    }
    let mut written: Vec<(&PathBuf, &BatchEdit)> = Vec::new();
    for (path, entry) in &staged {
        let name = path.file_name().unwrap();
        let apply = (|| {
            if let Some(cancel) = cancel {
                cancel.check()?;
            }
            if read_at(&entry.directory, name, 4 * 1024 * 1024)? != entry.before {
                return Err(error(format!(
                    "{} changed during batch edit",
                    path.display()
                )));
            }
            write_at(&entry.directory, name, entry.after.as_bytes())
        })();
        if let Err(err) = apply {
            let mut rollback_failed = Vec::new();
            for (old_path, old) in written.into_iter().rev() {
                let name = old_path.file_name().unwrap();
                if !read_at(&old.directory, name, 4 * 1024 * 1024)
                    .is_ok_and(|bytes| bytes == old.after.as_bytes())
                    || write_at(&old.directory, name, &old.before).is_err()
                {
                    rollback_failed.push(old_path.display().to_string());
                }
            }
            return if rollback_failed.is_empty() {
                Err(err)
            } else {
                Err(error(format!(
                    "{err}; could not safely roll back {}",
                    rollback_failed.join(", ")
                )))
            };
        }
        written.push((path, entry));
    }
    Ok(format!("Updated {} files", staged.len()))
}

fn search_paths(
    workspace: &Path,
    base: &Path,
    glob: bool,
    pattern: &str,
    context: Option<usize>,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    use std::io::Read;
    if pattern.len() > 4096 {
        return Err(error("search pattern exceeds the size limit"));
    }
    let pattern = if glob {
        let mut regex = String::from("^");
        let mut chars = pattern.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '*' if chars.peek() == Some(&'*') => {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        chars.next();
                        regex.push_str("(?:.*/)?");
                    } else {
                        regex.push_str(".*");
                    }
                }
                '*' => regex.push_str("[^/]*"),
                '?' => regex.push_str("[^/]"),
                character => regex.push_str(&regex::escape(&character.to_string())),
            }
        }
        regex.push('$');
        regex
    } else {
        pattern.to_owned()
    };
    let regex = regex::Regex::new(&pattern).map_err(io::Error::other)?;
    let mut directories = vec![base.to_owned()];
    let mut matches = Vec::new();
    let mut visited = 0;
    let mut scanned = 0;
    while let Some(folder) = directories.pop() {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        for entry in fs::read_dir(folder)?.filter_map(Result::ok) {
            if visited >= 20_000
                || matches.len() >= if context.is_some() { 18 } else { 100 }
                || scanned >= 32 * 1024 * 1024
            {
                matches.push("Search output or scan limit reached.".into());
                return Ok(matches.join("\n"));
            }
            visited += 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && entry.file_name() != ".git" && entry.file_name() != "node_modules" {
                directories.push(entry.path());
            }
            if !kind.is_file() {
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(workspace).unwrap_or(&path);
            if glob {
                if regex.is_match(&path.strip_prefix(base).unwrap_or(&path).to_string_lossy()) {
                    matches.push(relative.display().to_string());
                }
            } else {
                let Ok(file) = open_workspace_path(base, &path) else {
                    continue;
                };
                if !file.metadata()?.is_file() {
                    continue;
                }
                let mut bytes = Vec::new();
                file.take(512 * 1024).read_to_end(&mut bytes)?;
                scanned += bytes.len();
                if bytes.contains(&0) {
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    continue;
                };
                if let Some(radius) = context {
                    let lines: Vec<_> = text.lines().collect();
                    let mut covered = 0;
                    for (index, line) in lines.iter().enumerate() {
                        if index < covered || !regex.is_match(line) {
                            continue;
                        }
                        let start = index.saturating_sub(radius).max(covered);
                        let end = (index + radius + 1).min(lines.len());
                        let snippet = (start..end)
                            .map(|i| {
                                format!(
                                    "{}{}  {}",
                                    if regex.is_match(lines[i]) { ">" } else { " " },
                                    i + 1,
                                    lines[i].chars().take(240).collect::<String>(),
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        matches.push(format!("{}:{}\n{snippet}", relative.display(), index + 1));
                        covered = end;
                        if matches.len() >= 18 {
                            break;
                        }
                    }
                } else {
                    for (i, line) in text
                        .lines()
                        .enumerate()
                        .filter(|(_, line)| regex.is_match(line))
                        .take(100 - matches.len())
                    {
                        matches.push(format!(
                            "{}:{}:{}",
                            relative.display(),
                            i + 1,
                            line.chars().take(300).collect::<String>()
                        ));
                    }
                }
            }
        }
    }
    matches.sort();
    Ok(matches.join("\n"))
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
    let git = scheduler::find("git").ok_or_else(|| error("Git is unavailable"))?;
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

pub(crate) fn read_at(dir: &File, name: &std::ffi::OsStr, limit: usize) -> io::Result<Vec<u8>> {
    use std::{
        ffi::CString,
        io::Read,
        os::{fd::FromRawFd, unix::ffi::OsStrExt},
    };
    let name = CString::new(name.as_bytes())?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.is_file() {
        return Err(error("expected a regular file"));
    }
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(error("file is too large to edit in one operation"));
    }
    Ok(bytes)
}

pub(crate) fn write_at(dir: &File, name: &std::ffi::OsStr, contents: &[u8]) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::{fd::FromRawFd, unix::ffi::OsStrExt},
    };
    if contents.len() > 4 * 1024 * 1024 {
        return Err(error("file content exceeds the edit size limit"));
    }
    let name = CString::new(name.as_bytes())?;
    let temporary = CString::new(format!(".eirene-edit-{}", uuid::Uuid::new_v4()))?;
    let directory = dir.as_raw_fd();
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    let found = unsafe {
        libc::fstatat(
            directory,
            name.as_ptr(),
            metadata.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    let mode = if found == 0 {
        let file = unsafe { metadata.assume_init() };
        if file.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(error("destination must be a regular file"));
        }
        file.st_mode & 0o777
    } else {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
        0o600
    };
    let fd = unsafe {
        libc::openat(
            directory,
            temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let result = (|| {
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(contents)?;
        if unsafe { libc::fchmod(file.as_raw_fd(), mode) } != 0 {
            return Err(io::Error::last_os_error());
        }
        file.sync_all()?;
        if unsafe { libc::renameat(directory, temporary.as_ptr(), directory, name.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        unsafe { libc::unlinkat(directory, temporary.as_ptr(), 0) };
    }
    result
}

pub(crate) fn open_workspace_path(workspace: &Path, path: &Path) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let relative = path.strip_prefix(workspace).map_err(io::Error::other)?;
    let mut dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(workspace)?;
    let mut parts = relative.components().peekable();
    while let Some(std::path::Component::Normal(name)) = parts.next() {
        let name = CString::new(name.as_bytes())?;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if parts.peek().is_some() {
                libc::O_DIRECTORY
            } else {
                0
            };
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        dir = unsafe { File::from_raw_fd(fd) };
    }
    Ok(dir)
}
