use super::*;
#[cfg(unix)]
use std::process::ChildStdin;
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

/// The config key a workspace's local-scope servers live under.
pub fn workspace_key(workspace: &Path) -> String {
    workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf())
        .display()
        .to_string()
}

/// The project-scope servers: the workspace's shared `.mcp.json`, in the
/// Claude-compatible `mcpServers` format. Malformed files and entries are
/// skipped rather than failing the whole list.
fn project_servers(workspace: &Path) -> Vec<(String, Value)> {
    let Ok(text) = fs::read_to_string(workspace.join(".mcp.json")) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    value["mcpServers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, definition)| definition.is_object())
        .map(|(name, definition)| (name.clone(), definition.clone()))
        .collect()
}

/// Whether a failed probe reads like a credentials problem: the server
/// turned the request away because it was not authorized.
pub fn needs_sign_in(error: &str) -> bool {
    let text = crate::plain(error).to_ascii_lowercase();
    [
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "authentication",
        "credentials",
        "invalid token",
        "expired",
    ]
    .iter()
    .any(|mark| text.contains(mark))
}

/// Every server visible to a workspace, merged by precedence: the user scope
/// first, then the workspace's `.mcp.json` (project scope), then the servers
/// added for this workspace alone (local scope) — each overriding the one
/// before it, like Claude Code's scopes. Plugin-provided servers fill the
/// gaps below all three.
pub fn available_servers(workspace: Option<&Path>) -> io::Result<BTreeMap<String, (Value, bool)>> {
    let config = crate::config::Config::load()?;
    let enabled = config.extension("mcp_enabled");
    let mut rows = BTreeMap::new();
    for (name, definition) in config
        .extension("mcp_servers")
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, value)| value.is_object())
    {
        rows.insert(name.clone(), (definition.clone(), enabled[name] == true));
    }
    if let Some(workspace) = workspace {
        for (name, definition) in project_servers(workspace) {
            let on = enabled[name.as_str()] == true;
            rows.insert(name, (definition, on));
        }
        let key = workspace_key(workspace);
        for (name, definition) in config.extension("workspace_mcp_servers")[key.as_str()]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, value)| value.is_object())
        {
            rows.insert(name.clone(), (definition.clone(), enabled[name] == true));
        }
    }
    for (owner, plugin) in crate::mcp::plugins()? {
        let trusted = crate::mcp::trusted(&config, &owner);
        for (name, definition) in plugin.manifest["mcp_servers"]
            .as_object()
            .into_iter()
            .flatten()
        {
            if !definition.is_object() {
                continue;
            }
            let key = if plugin.manifest["imported"] == true {
                format!("{owner}__{name}")
            } else {
                name.clone()
            };
            let root = plugin.root.to_string_lossy();
            let expand = |text: &str| {
                text.replace("${CLAUDE_PLUGIN_ROOT}", &root)
                    .replace("${PLUGIN_ROOT}", &root)
                    .replace("${CODEX_PLUGIN_ROOT}", &root)
            };
            let mut definition = definition.clone();
            for field in ["command", "url"] {
                if let Some(value) = definition[field].as_str() {
                    definition[field] = json!(expand(value));
                }
            }
            for field in ["command", "args", "read_paths", "write_paths"] {
                if let Some(values) = definition[field].as_array_mut() {
                    for value in values {
                        if let Some(text) = value.as_str() {
                            *value = json!(expand(text));
                        }
                    }
                }
            }
            if definition["read_paths"].is_null() {
                definition["read_paths"] = json!([]);
            }
            if let Some(paths) = definition["read_paths"].as_array_mut() {
                paths.push(json!(plugin.root));
            }
            definition["_plugin"] = json!(owner);
            definition["_plugin_untrusted"] = json!(!trusted);
            rows.entry(key.clone())
                .or_insert((definition, trusted && enabled[&key] != false));
        }
    }
    for (name, (definition, _)) in &mut rows {
        definition["_name"] = json!(name);
    }
    Ok(rows)
}

pub fn servers(workspace: Option<&Path>) -> io::Result<BTreeMap<String, Value>> {
    Ok(available_servers(workspace)?
        .into_iter()
        .filter_map(|(name, (definition, enabled))| enabled.then_some((name, definition)))
        .collect())
}

pub fn skill_files() -> io::Result<BTreeMap<String, PathBuf>> {
    let folder = home()?.join("skills");
    let config = crate::config::Config::load()?;
    let plugins = crate::mcp::plugins()?;
    let mut catalog = BTreeMap::new();
    for (name, plugin) in &plugins {
        if crate::mcp::trusted(&config, name) {
            for path in crate::mcp::markdown(plugin, "skills") {
                if let Some(key) = skill_name(
                    &path,
                    if path.file_name().is_some_and(|name| name == "SKILL.md") {
                        path.parent().unwrap()
                    } else {
                        &path
                    },
                ) {
                    catalog.insert(format!("{name}/{key}"), path);
                }
            }
        }
    }
    if !folder.is_dir() {
        return Ok(catalog);
    }
    let folder = folder.canonicalize()?;
    let mut files = Vec::new();
    for entry in fs::read_dir(&folder)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "md") {
            files.push(path);
        } else if entry.file_type()?.is_dir() {
            let skill = path.join("SKILL.md");
            if skill.is_file() {
                files.push(skill);
            } else {
                for member in fs::read_dir(path)? {
                    let member = member?.path();
                    if member.extension().is_some_and(|ext| ext == "md") {
                        files.push(member);
                    } else if member.join("SKILL.md").is_file() {
                        files.push(member.join("SKILL.md"));
                    }
                }
            }
        }
    }
    files.sort();
    for file in files {
        let Ok(resolved) = file.canonicalize() else {
            continue;
        };
        if !resolved.starts_with(&folder)
            || !resolved.is_file()
            || resolved.metadata()?.len() > 65_536
        {
            continue;
        }
        let relative = file.strip_prefix(&folder).map_err(io::Error::other)?;
        let group = relative
            .iter()
            .next()
            .filter(|_| relative.components().count() > 1)
            .and_then(|name| name.to_str());
        // Python exports copies to skills/<plugin>/. They still belong to that plugin.
        let owner = group.filter(|group| plugins.contains_key(*group));
        if group.is_some_and(|group| config.extension("plugins")[group] == false)
            || owner.is_some_and(|owner| !crate::mcp::trusted(&config, owner))
        {
            continue;
        }
        let leaf = if file.file_name().is_some_and(|name| name == "SKILL.md") {
            relative.parent().unwrap()
        } else {
            relative
        };
        if let Some(name) = skill_name(&resolved, leaf) {
            let group = group.filter(|_| leaf.components().count() > 1).or(owner);
            let name = group.map_or_else(|| name.clone(), |group| format!("{group}/{name}"));
            catalog.insert(name, resolved);
        }
    }
    Ok(catalog)
}

fn skill_name(file: &Path, fallback: &Path) -> Option<String> {
    if file.metadata().ok()?.len() > 65_536 {
        return None;
    }
    let body = fs::read_to_string(file).ok()?;
    let name = body
        .strip_prefix("---\n")
        .and_then(|text| text.split_once("\n---"))
        .and_then(|(head, _)| head.lines().find_map(|line| line.strip_prefix("name:")))
        .map(|name| name.trim().trim_matches(['\'', '"']))
        .filter(|name| crate::mcp::valid_name(name))
        .or_else(|| fallback.file_stem().and_then(|name| name.to_str()))?;
    Some(name.to_owned())
}

// Named --skills selections are eager. For automatic discovery, advertise
// descriptions only. A model can select a name, never a path. Keep a snapshot
// so later file changes cannot swap a different document into a call.
#[derive(Default)]
pub(super) struct Skills {
    pub prompt: String,
    bodies: BTreeMap<String, String>,
}

impl Skills {
    pub fn new(chosen: Option<&[String]>, interactive: bool) -> io::Result<Self> {
        let mut skills = Self::default();
        if chosen.is_some_and(|names| names.is_empty()) {
            return Ok(skills);
        }
        let config = crate::config::Config::load()?;
        for (name, file) in skill_files()? {
            if interactive
                && (name == "ponytail/ponytail"
                    || chosen.is_none() && name.starts_with("ponytail/"))
            {
                continue;
            }
            let allowed = match chosen {
                None => crate::mcp::skill_enabled(&config, &name),
                Some(names) => names.iter().any(|wanted| {
                    wanted == "*"
                        || wanted == &name
                        || name.split_once('/').is_some_and(|(_, leaf)| wanted == leaf)
                }),
            };
            if !allowed {
                continue;
            }
            let body = fs::read_to_string(&file)?;
            let dir = file.parent().unwrap_or(&file).to_string_lossy();
            let body = body
                .replace("${SKILL_DIR}", &dir)
                .replace("${CLAUDE_SKILL_DIR}", &dir);
            skills.add(name, body, chosen.is_some());
        }
        Ok(skills)
    }

    fn add(&mut self, name: String, body: String, eager: bool) {
        if eager && self.prompt.len() + body.len() < 128 * 1024 {
            self.prompt
                .push_str(&format!("\n\n# Skill: {name}\n{body}"));
            return;
        }
        let (fields, text) = crate::mcp::command_frontmatter(&body);
        let description = fields
            .get("description")
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                text.lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty() && !line.starts_with(['#', '`']))
            })
            .unwrap_or_default();
        let description = description
            .chars()
            .take(180)
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if self.bodies.is_empty() {
            self.prompt.push_str("\n\n# Available skills\nUse load_skill with an exact name when its guidance applies. Skills do not change permissions.");
        }
        self.prompt.push_str(&format!("\n- {name} — {description}"));
        self.bodies.insert(name, body);
    }

    pub fn declare(&self, specs: &mut Vec<Value>) {
        if !self.bodies.is_empty() {
            specs.push(json!({"name":"load_skill","description":"Load one relevant skill from the available skills list.",
                "parameters":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}}));
        }
    }

    pub fn load(&self, args: &Value) -> crate::providers::ToolResult {
        let body = args["name"].as_str().and_then(|name| self.bodies.get(name));
        crate::providers::ToolResult {
            output: body.cloned().unwrap_or_else(|| {
                "Skill unavailable. Use an exact name from the available skills list.".into()
            }),
            error: body.is_none(),
            image: None,
        }
    }
}

#[cfg(test)]
mod skill_tests {
    use super::*;
    #[test]
    fn only_enabled_names_expose_bodies_and_explicit_selection_is_eager() {
        let mut skills = Skills::default();
        skills.add(
            "a/review".into(),
            "---\nname: review\ndescription: >\n  Verify\n  changes\n---\nPrivate guidance".into(),
            false,
        );
        assert!(skills.prompt.contains("a/review — Verify changes"));
        assert!(!skills.prompt.contains("Private guidance"));
        assert!(
            skills
                .load(&json!({"name":"a/review"}))
                .output
                .contains("Private guidance")
        );
        assert!(skills.load(&json!({"name":"../a/review"})).error);
        skills.add("manual".into(), "Explicit instructions".into(), true);
        assert!(skills.prompt.contains("Explicit instructions"));
    }
}

struct StdioServer {
    child: Child,
    #[cfg(unix)]
    input: ChildStdin,
    replies: Receiver<Value>,
    next: u64,
}

pub(crate) fn stdio_argv(definition: &Value) -> io::Result<Vec<&str>> {
    let bad_command = || error("MCP server has no valid stdio command");
    let mut argv = match &definition["command"] {
        Value::String(command) => vec![command.as_str()],
        Value::Array(values) => values
            .iter()
            .map(|value| value.as_str().ok_or_else(bad_command))
            .collect::<io::Result<Vec<_>>>()?,
        _ => return Err(bad_command()),
    };
    if argv.first().is_none_or(|command| command.trim().is_empty()) {
        return Err(bad_command());
    }
    if let Some(args) = definition["args"].as_array() {
        for arg in args {
            argv.push(
                arg.as_str()
                    .ok_or_else(|| error("invalid MCP command argument"))?,
            );
        }
    }
    Ok(argv)
}

// GUI launches often have a minimal PATH. Keep the helper's search path
// deterministic, including both Homebrew prefixes for env-based shebangs.
#[cfg(any(target_os = "macos", all(test, unix)))]
const MAC_MCP_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

#[cfg(any(target_os = "macos", all(test, unix)))]
fn mac_mcp_command(name: &str, path: Option<&str>, working: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if path.is_none()
        && let Some(found) = scheduler::find(name)
    {
        return std::path::absolute(found).ok();
    }
    std::env::split_paths(path.unwrap_or(MAC_MCP_PATH))
        .map(|dir| working.join(dir).join(name))
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(all(test, unix))]
#[test]
fn mac_mcp_lookup_respects_server_path() -> io::Result<()> {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(dir.join("tools bin"))?;
    std::os::unix::fs::symlink("/bin/sh", dir.join("tools bin/sh"))?;
    assert_eq!(
        mac_mcp_command("sh", Some("missing:tools bin:/bin"), &dir),
        Some(dir.join("tools bin/sh"))
    );
    assert_eq!(mac_mcp_command("sh", Some("missing"), &dir), None);
    assert!(mac_mcp_command("sh", None, &dir).is_some());
    std::fs::remove_dir_all(dir)
}

impl StdioServer {
    fn open(definition: &Value, cwd: &Path, task: &Task) -> io::Result<Self> {
        use std::io::Read;
        let argv = stdio_argv(definition)?;
        let working = if let Some(raw) = definition["cwd"].as_str().filter(|raw| !raw.is_empty()) {
            let path = cwd.join(raw).canonicalize()?;
            if !path.starts_with(cwd) || !path.is_dir() {
                return Err(error("MCP working directory must be inside the workspace"));
            }
            path
        } else {
            cwd.to_path_buf()
        };
        let mut env = Vec::new();
        for (name, value) in definition["env"].as_object().into_iter().flatten() {
            if let Some(value) = value.as_str() {
                env.push((name.as_str(), value));
            }
        }
        let mut command = if task.access == "full-access" {
            let mut command = Command::new(argv[0]);
            command.envs(env);
            command
        } else {
            let mut aliases = Vec::new();
            let mut reads = configured_paths(definition, "read_paths", cwd, &mut aliases)?;
            let writes = configured_paths(definition, "write_paths", cwd, &mut aliases)?;
            let executable_path = Path::new(argv[0]);
            let found = if executable_path.components().count() > 1 {
                Some(working.join(crate::sessions::expand_home(executable_path.to_owned())?))
            } else {
                #[cfg(target_os = "macos")]
                {
                    mac_mcp_command(argv[0], definition["env"]["PATH"].as_str(), &working)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    scheduler::find(argv[0])
                }
            }
            .ok_or_else(|| error("MCP executable is not on PATH"))?;
            let target = found.canonicalize()?;
            if !target.is_file() {
                return Err(error("MCP executable is not a regular file"));
            }
            let visible = |path: &Path| {
                path.starts_with("/usr")
                    || path.starts_with("/bin")
                    || path.starts_with(cwd)
                    || reads
                        .iter()
                        .chain(&writes)
                        .any(|grant| path.starts_with(grant))
            };
            #[cfg(target_os = "macos")]
            if found != target {
                aliases.push((found.clone(), target.clone()));
            }
            let preserve_launcher = cfg!(target_os = "macos") || visible(&found);
            if !visible(&target) {
                reads.push(target.clone());
            }
            // Keep the original launcher when visible. Interpreter symlinks inside
            // a virtualenv use the launcher path to find their configuration.
            let executable = if preserve_launcher { found } else { target };
            let runtime_home = definition["_runtime_home"]
                .as_str()
                .and_then(|value| Path::new(value).canonicalize().ok());
            if let Some(path) = runtime_home.as_deref()
                && path.starts_with(home()?.join("mcp-runtime"))
                && writes.iter().any(|grant| path.starts_with(grant))
                && !env.iter().any(|(name, _)| *name == "HOME")
                && let Some(path) = path.to_str()
            {
                env.push(("HOME", path));
            }
            #[cfg(target_os = "macos")]
            if !env.iter().any(|(name, _)| *name == "PATH") {
                env.push(("PATH", MAC_MCP_PATH));
            }
            #[cfg(unix)]
            let mut command = crate::sandbox::helper_with_grants(
                cwd,
                &working,
                false,
                crate::sandbox::Grants {
                    reads: &reads,
                    writes: &writes,
                    aliases: &aliases,
                },
                &env,
                definition["network"] == true,
            )?;
            #[cfg(windows)]
            let mut command = native_tools::isolated_at(
                cwd,
                &working,
                false,
                &reads,
                &writes,
                &env,
                definition["network"] == true,
            )?;
            command.arg(executable);
            command
        };
        command
            .args(&argv[1..])
            .current_dir(working)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn()?;
        #[cfg(unix)]
        let input = child.stdin.take().unwrap();
        let mut output = io::BufReader::new(child.stdout.take().unwrap());
        let (send, replies) = mpsc::sync_channel(32);
        std::thread::spawn(move || {
            loop {
                let mut line = Vec::new();
                match (&mut output).take(1_048_576).read_until(b'\n', &mut line) {
                    Ok(n) if n > 0 && line.ends_with(b"\n") => {}
                    _ => break,
                }
                if let Ok(value) = serde_json::from_slice(&line)
                    && send.send(value).is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            #[cfg(unix)]
            input,
            replies,
            next: 0,
        })
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        #[cfg(unix)]
        let input = &mut self.input;
        #[cfg(windows)]
        let input = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| error("MCP stdin closed"))?;
        serde_json::to_writer(&mut *input, &message)?;
        input.write_all(b"\n")
    }

    fn request(&mut self, method: &str, params: Value, deadline: Instant) -> io::Result<Value> {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            let reply = self
                .replies
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|err| error(format!("MCP {method}: {err}")))?;
            if reply["id"] == id && reply["method"].is_null() {
                return if let Some(problem) = reply.get("error") {
                    Err(error(format!("MCP {method}: {}", problem["message"])))
                } else {
                    reply
                        .get("result")
                        .cloned()
                        .ok_or_else(|| error("missing MCP result"))
                };
            }
            if reply["method"].is_string() && !reply["id"].is_null() {
                self.send(json!({"jsonrpc":"2.0", "id": reply["id"], "error": {
                    "code": -32601, "message": "Server requests are disabled during unattended runs"
                }}))?;
            }
        }
    }
}

impl Drop for StdioServer {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // Give stdio servers EOF so the broker can commit writable grants
            // and release the AppContainer profile before forcing termination.
            drop(self.child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = self.child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum Server {
    Stdio(StdioServer),
    Http(HttpServer),
    Sse(SseServer),
}

impl Server {
    fn open(
        definition: &Value,
        cwd: &Path,
        task: &Task,
        deadline: Instant,
    ) -> io::Result<(Self, Value)> {
        let mut server = if definition["url"].is_string() {
            if definition["transport"] == "sse" || definition["type"] == "sse" {
                Self::Sse(SseServer::open(definition, deadline)?)
            } else {
                Self::Http(HttpServer::new(definition)?)
            }
        } else {
            Self::Stdio(StdioServer::open(definition, cwd, task)?)
        };
        let init = server.request(
            "initialize",
            json!({"protocolVersion":"2024-11-05","capabilities":{},
            "clientInfo":{"name":"eirene","version":env!("CARGO_PKG_VERSION")}}),
            deadline,
        )?;
        let message = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        match &mut server {
            Self::Stdio(server) => server.send(message)?,
            Self::Sse(server) => server.post(message, deadline)?,
            Self::Http(server) => {
                if let Some(protocol) = init["protocolVersion"].as_str() {
                    server.protocol = Some(protocol.into());
                }
                server.exchange(message, deadline)?;
            }
        }
        Ok((server, init["capabilities"].clone()))
    }

    fn request(&mut self, method: &str, params: Value, deadline: Instant) -> io::Result<Value> {
        match self {
            Self::Stdio(server) => server.request(method, params, deadline),
            Self::Sse(server) => server.request(method, params, deadline),
            Self::Http(server) => {
                server.next += 1;
                let id = server.next;
                let row = server.exchange(
                    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
                    deadline,
                )?;
                if row["id"] != id {
                    return Err(error("MCP response ID did not match"));
                }
                row.get("result")
                    .cloned()
                    .ok_or_else(|| error(format!("MCP {method}: {}", row["error"]["message"])))
            }
        }
    }
}

struct HttpServer {
    url: String,
    headers: BTreeMap<String, String>,
    session: Option<String>,
    protocol: Option<String>,
    next: u64,
}
impl HttpServer {
    fn new(definition: &Value) -> io::Result<Self> {
        let url = definition["url"]
            .as_str()
            .ok_or_else(|| error("MCP server URL missing"))?;
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(error("MCP URL must use HTTP or HTTPS"));
        }
        let mut headers: BTreeMap<String, String> = definition["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, val)| val.as_str().map(|value| (name.clone(), value.to_owned())))
            .collect();
        if let Some(name) = definition["_name"].as_str()
            && let Some(token) = crate::mcp_oauth::bearer(name, url)?
        {
            headers.retain(|name, _| !name.eq_ignore_ascii_case("authorization"));
            headers.insert("Authorization".into(), format!("Bearer {token}"));
        }
        Ok(Self {
            url: url.into(),
            headers,
            session: None,
            protocol: None,
            next: 0,
        })
    }

    fn config(&self, message: Option<&Value>) -> io::Result<String> {
        let mut config = format!("url = {}\n", json!(self.url));
        let mut headers = self.headers.clone();
        if let Some(message) = message {
            config.push_str(&format!("data-binary = {}\n", json!(message.to_string())));
            headers.insert("Content-Type".into(), "application/json".into());
        }
        headers.insert(
            "Accept".into(),
            if message.is_some() {
                "application/json, text/event-stream"
            } else {
                "text/event-stream"
            }
            .into(),
        );
        if let Some(session) = &self.session {
            headers.insert("Mcp-Session-Id".into(), session.clone());
        }
        if let Some(protocol) = &self.protocol {
            headers.insert("MCP-Protocol-Version".into(), protocol.clone());
        }
        for (name, value) in &headers {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                || value.contains(['\r', '\n', '\0'])
            {
                return Err(error("invalid MCP HTTP header"));
            }
            config.push_str(&format!("header = {}\n", json!(format!("{name}: {value}"))));
        }
        Ok(config)
    }

    fn transfer(&self, message: &Value, deadline: Instant) -> io::Result<String> {
        let config = self.config(Some(message))?;
        let input = private_input(config.as_bytes())?;
        let mut curl = Command::new("curl");
        // --show-error keeps the failure's HTTP status in stderr even under
        // --silent, so a 401/403 reads as the credentials problem it is.
        curl.args([
            "--disable",
            "--silent",
            "--show-error",
            "--fail",
            "--include",
            "--proto",
            "=https,http",
            "--max-filesize",
            "1048576",
            "--config",
            "-",
        ]);
        scheduler::checked_with_input(
            &mut curl,
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(45)),
            input,
        )
    }

    fn exchange(&mut self, message: Value, deadline: Instant) -> io::Result<Value> {
        let output = self.transfer(&message, deadline)?;
        let mut response = output.as_str();
        while response.starts_with("HTTP/") {
            let Some((headers, body)) = response
                .split_once("\r\n\r\n")
                .or_else(|| response.split_once("\n\n"))
            else {
                break;
            };
            if let Some(session) = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find_map(|(name, value)| {
                    name.eq_ignore_ascii_case("mcp-session-id")
                        .then(|| value.trim())
                })
            {
                self.session = Some(session.to_owned());
            }
            response = body;
        }
        if message["id"].is_null() {
            return Ok(Value::Null);
        }
        if let Ok(value) = serde_json::from_str(response) {
            return Ok(value);
        }
        response
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|row| row["id"] == message["id"])
            .ok_or_else(|| error("invalid MCP HTTP response"))
    }
}

struct SseServer {
    child: Child,
    replies: Receiver<(String, String)>,
    http: HttpServer,
}

impl SseServer {
    fn open(definition: &Value, deadline: Instant) -> io::Result<Self> {
        let http = HttpServer::new(definition)?;
        let mut child = Command::new("curl")
            .args([
                "--disable",
                "--silent",
                "--fail",
                "--no-buffer",
                "--proto",
                "=https,http",
                "--config",
                "-",
            ])
            .stdin(private_input(http.config(None)?.as_bytes())?)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = io::BufReader::new(child.stdout.take().unwrap());
        let (send, replies) = mpsc::sync_channel(32);
        std::thread::spawn(move || {
            while let Ok(Some(event)) = read_sse(&mut input) {
                if send.send(event).is_err() {
                    break;
                }
            }
        });
        let mut server = Self {
            child,
            replies,
            http,
        };
        loop {
            let (kind, data) = server.event(deadline)?;
            if kind == "endpoint" {
                server.http.url = sse_endpoint(&server.http.url, &data)?;
                return Ok(server);
            }
        }
    }

    fn event(&self, deadline: Instant) -> io::Result<(String, String)> {
        self.replies
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|err| error(format!("MCP SSE: {err}")))
    }

    fn post(&self, message: Value, deadline: Instant) -> io::Result<()> {
        self.http.transfer(&message, deadline).map(drop)
    }

    fn request(&mut self, method: &str, params: Value, deadline: Instant) -> io::Result<Value> {
        self.http.next += 1;
        let id = self.http.next;
        self.post(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            deadline,
        )?;
        loop {
            let (kind, data) = self.event(deadline)?;
            if kind != "message" {
                continue;
            }
            let row: Value = serde_json::from_str(&data)?;
            if row["id"] == id && row["method"].is_null() {
                return row
                    .get("result")
                    .cloned()
                    .ok_or_else(|| error(format!("MCP {method}: {}", row["error"]["message"])));
            }
            if row["method"].is_string() && !row["id"].is_null() {
                self.post(json!({"jsonrpc":"2.0","id":row["id"],"error":{"code":-32601,"message":"Request unavailable"}}), deadline)?;
            }
        }
    }
}

impl Drop for SseServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_sse(input: &mut impl BufRead) -> io::Result<Option<(String, String)>> {
    use std::io::Read;
    let mut kind = String::from("message");
    let mut data = Vec::new();
    let mut bytes = 0;
    loop {
        let mut line = String::new();
        let n = input.take(1_048_577).read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        bytes += n;
        if bytes > 1_048_576 {
            return Err(error("MCP SSE event exceeds the size limit"));
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if !data.is_empty() {
                return Ok(Some((kind, data.join("\n"))));
            }
            kind = "message".into();
            bytes = 0;
        } else if let Some(value) = line.strip_prefix("event:") {
            kind = value.trim().into();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value).to_owned());
        }
    }
}

fn sse_endpoint(origin: &str, endpoint: &str) -> io::Result<String> {
    fn authority(url: &str) -> Option<&str> {
        let (_, rest) = url.split_once("://")?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        url.get(..url.len() - rest.len() + end)
    }
    let endpoint = endpoint.trim();
    let base = authority(origin).ok_or_else(|| error("invalid MCP SSE origin"))?;
    if endpoint.contains(['\r', '\n', '\\', '\0']) {
        return Err(error("invalid MCP SSE endpoint"));
    }
    if endpoint.starts_with('/') && !endpoint.starts_with("//") {
        return Ok(format!("{base}{endpoint}"));
    }
    if authority(endpoint) == Some(base) && !endpoint[base.len()..].is_empty() {
        return Ok(endpoint.into());
    }
    Err(error("MCP SSE endpoint must use the server's origin"))
}

#[cfg(test)]
mod tests {
    use super::{read_sse, sse_endpoint};
    use std::io::Cursor;

    #[test]
    fn parses_sse_frames_and_keeps_authentication_on_origin() {
        let mut stream = Cursor::new(b": ping\r\n\r\nevent: endpoint\ndata: /messages\n\nevent: message\ndata: {\ndata: }\n\n");
        assert_eq!(
            read_sse(&mut stream).unwrap().unwrap(),
            ("endpoint".into(), "/messages".into())
        );
        assert_eq!(
            read_sse(&mut stream).unwrap().unwrap(),
            ("message".into(), "{\n}".into())
        );
        assert_eq!(
            sse_endpoint("https://fixture.invalid/events", "/messages").unwrap(),
            "https://fixture.invalid/messages"
        );
        assert!(
            sse_endpoint(
                "https://fixture.invalid/events",
                "https://other.invalid/messages"
            )
            .is_err()
        );
        assert!(
            sse_endpoint("https://fixture.invalid/events", "//other.invalid/messages").is_err()
        );
    }
}

fn configured_paths(
    definition: &Value,
    field: &str,
    cwd: &Path,
    aliases: &mut Vec<(PathBuf, PathBuf)>,
) -> io::Result<Vec<PathBuf>> {
    definition[field]
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| {
            let path = crate::sessions::expand_home(
                value
                    .as_str()
                    .ok_or_else(|| error("invalid MCP path grant"))?
                    .into(),
            )?;
            let requested = cwd.join(path);
            let path = requested.canonicalize()?;
            // Preserve the requested spelling even when an intermediate
            // directory is a link. Never pass traversal components to bwrap.
            if cfg!(unix)
                && requested != path
                && !requested
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                aliases.push((requested, path.clone()));
            }
            if path.parent().is_none() {
                return Err(error(
                    "an MCP path grant must be more specific than the filesystem root",
                ));
            }
            Ok(path)
        })
        .collect()
}

pub(crate) fn private_input(payload: &[u8]) -> io::Result<Stdio> {
    private_input_file(payload).map(Stdio::from)
}

pub(super) fn private_input_file(payload: &[u8]) -> io::Result<std::fs::File> {
    use std::io::{Seek, SeekFrom};
    let dir = home()?;
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!(".input-{}", uuid::Uuid::new_v4()));
    let mut input = crate::storage::private_file()
        .create_new(true)
        .open(&path)?;
    fs::remove_file(&path)?;
    input.write_all(payload)?;
    input.seek(SeekFrom::Start(0))?;
    Ok(input)
}

pub fn test_server(definition: &Value, workspace: &Path, full: bool) -> io::Result<usize> {
    if definition["_plugin_untrusted"] == true {
        return Err(error("trust the plugin before testing its connector"));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let task = Task {
        access: if full {
            "full-access".into()
        } else {
            "sandboxed".into()
        },
        ..Task::default()
    };
    let (mut server, capabilities) = Server::open(definition, workspace, &task, deadline)?;
    if capabilities.get("resources").is_some() && capabilities.get("tools").is_none() {
        server.request("resources/list", json!({}), deadline)?;
        return Ok(0);
    }
    Ok(server.request("tools/list", json!({}), deadline)?["tools"]
        .as_array()
        .map_or(0, Vec::len))
}

/// Like [`test_server`], but returns the discovered tools as `(name, description)`
/// pairs so a caller can summarize them instead of only counting them.
pub fn probe_server(
    definition: &Value,
    workspace: &Path,
    full: bool,
) -> io::Result<Vec<(String, String)>> {
    if definition["_plugin_untrusted"] == true {
        return Err(error("trust the plugin before testing its connector"));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let task = Task {
        access: if full {
            "full-access".into()
        } else {
            "sandboxed".into()
        },
        ..Task::default()
    };
    let (mut server, capabilities) = Server::open(definition, workspace, &task, deadline)?;
    if capabilities.get("resources").is_some() && capabilities.get("tools").is_none() {
        server.request("resources/list", json!({}), deadline)?;
        return Ok(Vec::new());
    }
    let tools = server.request("tools/list", json!({}), deadline)?["tools"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok(tools
        .iter()
        .filter_map(|tool| {
            let name = tool["name"].as_str()?.to_owned();
            let description = tool["description"].as_str().unwrap_or_default().to_owned();
            Some((name, description))
        })
        .collect())
}

pub fn run_hook(
    workspace: &Path,
    plugin: &Path,
    (data, settings): (&Path, &Path),
    script: &str,
    payload: &str,
    timeout: Duration,
) -> io::Result<String> {
    let data = data.canonicalize()?;
    let settings = settings.canonicalize()?;
    let config_dir = settings
        .to_str()
        .ok_or_else(|| error("non-UTF-8 plugin settings path"))?;
    let writes = if settings == data {
        vec![data.clone()]
    } else {
        vec![data.clone(), settings.clone()]
    };
    let root = plugin
        .to_str()
        .ok_or_else(|| error("non-UTF-8 plugin path"))?;
    let location = data
        .to_str()
        .ok_or_else(|| error("non-UTF-8 plugin data path"))?;
    let mut command = native_tools::isolated_with(
        workspace,
        false,
        &[plugin.to_owned()],
        &writes,
        &[
            ("CLAUDE_PLUGIN_ROOT", root),
            ("CODEX_PLUGIN_ROOT", root),
            ("PLUGIN_ROOT", root),
            ("PLUGIN_DATA", location),
            ("CLAUDE_PLUGIN_DATA", location),
            ("XDG_CONFIG_HOME", config_dir),
        ],
        false,
    )?;
    #[cfg(unix)]
    command.args(["/bin/sh", "-c", script]);
    #[cfg(windows)]
    command.arg(crate::sandbox::powershell_path()?).args([
        "-NoLogo",
        "-NonInteractive",
        "-NoProfile",
        "-Command",
        script,
    ]);
    let output =
        scheduler::command_output(&mut command, timeout, private_input(payload.as_bytes())?)?;
    if output.status.code() == Some(2) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "prompt refused by a trusted plugin hook",
        ));
    }
    if !output.status.success() {
        let detail = crate::terminal_text(&String::from_utf8_lossy(&output.stderr));
        let detail: String = detail.trim().chars().take(240).collect();
        return Err(error(format!(
            "hook exited with {}: {detail}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .chars()
        .take(60_000)
        .collect())
}

#[derive(Default)]
pub struct Mcp {
    servers: Vec<Server>,
    names: BTreeMap<String, (usize, String)>,
    catalog: BTreeMap<String, (usize, Value)>,
    pub specs: Vec<Value>,
    resource_servers: BTreeMap<String, usize>,
}

impl Mcp {
    pub fn open(task: &Task, cwd: &Path, deadline: Instant) -> io::Result<Self> {
        Self::open_servers(task, cwd, deadline, None)
    }

    pub fn open_interactive(
        task: &Task,
        cwd: &Path,
        deadline: Instant,
        notice: &dyn Fn(String),
    ) -> io::Result<Self> {
        Self::open_servers(task, cwd, deadline, Some(notice))
    }

    fn open_servers(
        task: &Task,
        cwd: &Path,
        deadline: Instant,
        notice: Option<&dyn Fn(String)>,
    ) -> io::Result<Self> {
        let mut mcp = Self::default();
        if !task.tools.iter().any(|group| group == "mcp") || task.mcp_servers.is_empty() {
            return Ok(mcp);
        }
        let definitions = servers(Some(cwd))?;
        let names = if task.mcp_servers.iter().any(|name| name == "*") {
            definitions.keys().collect::<Vec<_>>()
        } else {
            task.mcp_servers.iter().collect()
        };
        // Interactive servers are independent. Discover a bounded batch in parallel,
        // then register results in configuration order to keep tool names stable.
        let batch_size = if notice.is_some() { 4 } else { 1 };
        for batch in names.chunks(batch_size) {
            let discover = |name: &str| {
                let definition = definitions
                    .get(name)
                    .ok_or_else(|| error(format!("MCP server {name:?} is not enabled")))?;
                Self::discover_server(definition, cwd, task, deadline)
            };
            let discovered = if let [name] = batch {
                vec![discover(name)]
            } else {
                std::thread::scope(|scope| {
                    let jobs: Vec<_> = batch
                        .iter()
                        .map(|name| scope.spawn(|| discover(name)))
                        .collect();
                    jobs.into_iter()
                        .map(|job| {
                            job.join().unwrap_or_else(|_| {
                                Err(error("MCP discovery stopped unexpectedly"))
                            })
                        })
                        .collect()
                })
            };
            for (name, result) in batch.iter().zip(discovered) {
                let result = result.and_then(|(server, resources, tools)| {
                    mcp.register_server(name, server, resources, tools)
                });
                if let Err(failure) = result {
                    let message = format!("MCP {name}: {failure}");
                    if let Some(notice) = notice {
                        notice(message);
                    } else {
                        return Err(error(message));
                    }
                }
            }
        }
        if !mcp.catalog.is_empty() {
            let labels = mcp
                .catalog
                .keys()
                .filter_map(|id| id.split_once('/').map(|(server, _)| server))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            mcp.specs.push(json!({"name":"mcp_search",
                "description":format!("Find tools on these MCP servers: {labels}. Search by keyword or server name. Pass an exact server/tool ID to get its input schema before calling mcp_invoke."),
                "parameters":{"type":"object","properties":{"query":{"type":"string"},"offset":{"type":"integer","minimum":0}},"required":["query"]}}));
            mcp.specs.push(json!({"name":"mcp_invoke",
                "description":"Call an MCP tool found with mcp_search. Use its exact server/tool ID and supply arguments matching its input schema.",
                "parameters":{"type":"object","properties":{"id":{"type":"string"},"arguments":{"type":"object","additionalProperties":true}},"required":["id","arguments"]}}));
        }
        if !mcp.resource_servers.is_empty() {
            let servers = mcp.resource_servers.keys().collect::<Vec<_>>();
            for (tool, description, field, required) in [
                (
                    "list_mcp_resources",
                    "List resources exposed by an MCP server.",
                    "cursor",
                    vec!["server"],
                ),
                (
                    "list_mcp_resource_templates",
                    "List URI templates exposed by an MCP server.",
                    "cursor",
                    vec!["server"],
                ),
                (
                    "read_mcp_resource",
                    "Read a resource by its exact URI from an MCP server.",
                    "uri",
                    vec!["server", "uri"],
                ),
            ] {
                mcp.specs.push(json!({"name":tool,"description":description,"parameters":{
                    "type":"object","properties":{"server":{"type":"string","enum":servers},(field):{"type":"string"}},
                    "required":required
                }}));
            }
        }
        Ok(mcp)
    }

    fn discover_server(
        definition: &Value,
        cwd: &Path,
        task: &Task,
        deadline: Instant,
    ) -> io::Result<(Server, bool, Vec<Value>)> {
        let timeout = definition["startup_timeout"]
            .as_u64()
            .unwrap_or(15)
            .clamp(1, 120);
        let startup = deadline.min(Instant::now() + Duration::from_secs(timeout));
        let (mut server, capabilities) = Server::open(definition, cwd, task, startup)?;
        let resources = capabilities.get("resources").is_some();
        if resources && capabilities.get("tools").is_none() {
            return Ok((server, resources, Vec::new()));
        }
        let mut cursor = None::<String>;
        let mut seen = std::collections::BTreeSet::new();
        let mut tools = Vec::new();
        loop {
            let params = cursor
                .as_deref()
                .map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
            let result = server.request("tools/list", params, startup)?;
            let page = result["tools"]
                .as_array()
                .ok_or_else(|| error("invalid tools/list response"))?;
            for tool in page {
                if tool["name"].as_str().is_none_or(str::is_empty) {
                    continue;
                }
                if tools.len() >= 4096 {
                    return Err(error("MCP catalog exceeds 4096 tools"));
                }
                tools.push(tool.clone());
            }
            let Some(next) = result["nextCursor"]
                .as_str()
                .filter(|cursor| !cursor.is_empty())
            else {
                break;
            };
            if seen.len() >= 100 || !seen.insert(next.to_owned()) {
                return Err(error("invalid MCP tool pagination"));
            }
            cursor = Some(next.to_owned());
        }
        Ok((server, resources, tools))
    }

    fn register_server(
        &mut self,
        name: &str,
        server: Server,
        resources: bool,
        tools: Vec<Value>,
    ) -> io::Result<()> {
        // Leave room for native tools and avoid sending large catalogs on every request.
        let defer = self.specs.len() + tools.len() > 48;
        for tool in tools {
            let original = tool["name"].as_str().expect("discovered tool has a name");
            if defer {
                self.catalog
                    .insert(format!("{name}/{original}"), (self.servers.len(), tool));
                continue;
            }
            let exported = format!("mcp_{}_{}", self.servers.len(), self.specs.len());
            let schema = tool["inputSchema"]
                .as_object()
                .map_or_else(|| json!({"type": "object"}), |schema| json!(schema));
            self.specs.push(json!({
                "name": exported,
                "description": format!("{name}/{original}: {}", tool["description"].as_str().unwrap_or("")),
                "parameters": schema,
            }));
            self.names
                .insert(exported, (self.servers.len(), original.to_owned()));
        }
        if resources {
            self.resource_servers
                .insert(name.into(), self.servers.len());
        }
        self.servers.push(server);
        Ok(())
    }

    fn search(&self, params: &Value) -> Value {
        let query = params["query"].as_str().unwrap_or("").trim();
        if let Some((_, tool)) = self.catalog.get(query) {
            return json!({"id":query,"description":tool["description"],"inputSchema":tool["inputSchema"]});
        }
        let query = query.to_lowercase();
        let offset = params["offset"].as_u64().unwrap_or(0) as usize;
        let mut matches = self
            .catalog
            .iter()
            .filter_map(|(id, (_, tool))| {
                let description = tool["description"].as_str().unwrap_or("");
                let key = id.to_lowercase();
                let text = description.to_lowercase();
                if !query
                    .split_whitespace()
                    .all(|word| key.contains(word) || text.contains(word))
                {
                    return None;
                }
                Some((!key.contains(&query), id, description))
            })
            .collect::<Vec<_>>();
        matches.sort_by_key(|row| row.0);
        let results = matches
            .iter()
            .skip(offset)
            .take(16)
            .map(|(_, id, description)| {
                let description = description.chars().take(180).collect::<String>();
                json!({"id":id,"description":description})
            })
            .collect::<Vec<_>>();
        let next = offset.saturating_add(results.len());
        json!({"results":results,"next_offset":(next < matches.len()).then_some(next)})
    }

    pub fn call(
        &mut self,
        name: &str,
        params: &Value,
        deadline: Instant,
    ) -> Option<crate::providers::ToolResult> {
        let resource = match name {
            "list_mcp_resources" => Some(("resources/list", "cursor")),
            "list_mcp_resource_templates" => Some(("resources/templates/list", "cursor")),
            "read_mcp_resource" => Some(("resources/read", "uri")),
            _ => None,
        };
        if let Some((method, field)) = resource {
            let result = (|| {
                let server = params["server"]
                    .as_str()
                    .and_then(|name| self.resource_servers.get(name))
                    .ok_or_else(|| error("unknown MCP resource server"))?;
                let request = match params.get(field) {
                    Some(Value::String(value)) if !value.is_empty() => json!({(field): value}),
                    None if field == "cursor" => json!({}),
                    _ => return Err(error(format!("expected {field}"))),
                };
                self.servers[*server].request(method, request, deadline)
            })();
            return Some(match result {
                Ok(value) => crate::providers::ToolResult {
                    output: value.to_string(),
                    error: false,
                    image: None,
                },
                Err(err) => crate::providers::ToolResult {
                    output: err.to_string(),
                    error: true,
                    image: None,
                },
            });
        }
        if name == "mcp_search" && !self.catalog.is_empty() {
            return Some(crate::providers::ToolResult {
                output: self.search(params).to_string(),
                error: false,
                image: None,
            });
        }
        let (index, original, params) = if name == "mcp_invoke" && !self.catalog.is_empty() {
            let tool = params["id"].as_str().and_then(|id| self.catalog.get(id));
            let Some((index, tool)) = tool.filter(|_| params["arguments"].is_object()) else {
                return Some(crate::providers::ToolResult {
                    output: "Expected an exact ID from mcp_search and an arguments object".into(),
                    error: true,
                    image: None,
                });
            };
            (index, tool["name"].as_str()?, &params["arguments"])
        } else {
            let (index, original) = self.names.get(name)?;
            (index, original.as_str(), params)
        };
        let result = self.servers[*index].request(
            "tools/call",
            json!({"name": original, "arguments": params}),
            deadline,
        );
        Some(match result {
            Ok(value) => crate::providers::ToolResult {
                output: value["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                error: value["isError"] == true,
                image: None,
            },
            Err(err) => crate::providers::ToolResult {
                output: err.to_string(),
                error: true,
                image: None,
            },
        })
    }
}

pub fn web_search(query: &str, remaining: Duration) -> io::Result<String> {
    use crate::search_api::Provider;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    if query.is_empty() || query.len() > 4_096 {
        return Err(error("search query must contain 1 to 4096 bytes"));
    }
    let start = Instant::now();
    let config = crate::config::Config::load()?;
    let mut providers: Vec<_> = Provider::ALL
        .into_iter()
        .filter(|p| config.search_available(*p))
        .collect();
    if providers.is_empty() {
        return Err(error(
            "configure /search-api or set TAVILY_API_KEY or EXA_API_KEY",
        ));
    }
    let count = providers.len();
    if count > 1 {
        providers.rotate_left(NEXT.fetch_add(1, Ordering::Relaxed) % count);
    }
    let mut failures = Vec::new();
    for (index, provider) in providers.into_iter().enumerate() {
        // Reserve time for fallback without extending the original tool deadline.
        let budget = remaining.saturating_sub(start.elapsed()) / (count - index) as u32;
        if budget.is_zero() {
            return Err(error("web search timed out"));
        }
        match search_provider(provider, config.search_api(provider), query, budget) {
            Ok(results) => return Ok(results),
            Err(err) => failures.push(format!("{}: {err}", provider.label())),
        }
    }
    Err(error(failures.join("; ")))
}

fn search_provider(
    provider: crate::search_api::Provider,
    search: &Value,
    query: &str,
    remaining: Duration,
) -> io::Result<String> {
    use crate::search_api::Provider;
    #[cfg(unix)]
    use std::os::fd::OwnedFd;
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;
    let start = Instant::now();
    let key = provider
        .env_key()
        .or_else(|| search["api_key"].as_str().map(str::to_owned))
        .or_else(|| {
            if search["api_key_ref"] != "keyring" {
                return None;
            }
            provider.credential("get", None).ok().flatten()
        })
        .ok_or_else(|| error("key unavailable; check /search-api"))?;
    let key = crate::search_api::validate_key(provider, &key).map_err(error)?;
    let payload = match provider {
        Provider::Tavily => json!({"query": query, "max_results": 5}),
        Provider::Exa => {
            json!({"query": query, "type": "auto", "numResults": 5, "contents": {"highlights": true}})
        }
    };
    #[cfg(unix)]
    let (read, mut write) = UnixStream::pair()?;
    #[cfg(windows)]
    let (read, mut write) = std::io::pipe()?;
    writeln!(write, "Authorization: Bearer {key}")?;
    drop(write);
    #[cfg(unix)]
    let read = OwnedFd::from(read);
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--silent",
        "--fail",
        "--proto",
        "=https",
        "--max-filesize",
        "1048576",
        "--header",
        "@-",
        "--header",
        "Content-Type: application/json",
        "--data-binary",
        &payload.to_string(),
        "--url",
        provider.url(),
    ]);
    let body = scheduler::checked_with_input(
        &mut command,
        remaining
            .saturating_sub(start.elapsed())
            .min(Duration::from_secs(25)),
        Stdio::from(read),
    )
    .map_err(|_| error("search request failed or timed out"))?;
    let response: Value = serde_json::from_str(&body)?;
    let results = response["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["url"]
                .as_str()
                .is_some_and(|url| !url.trim().is_empty())
        })
        .take(5)
        .map(|row| {
            let content = match provider {
                Provider::Tavily => row["content"].as_str().unwrap_or_default().to_owned(),
                Provider::Exa => row["highlights"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
            format!(
                "{}\n{}\n{}",
                row["title"].as_str().unwrap_or(""),
                row["url"].as_str().unwrap_or(""),
                content.chars().take(4000).collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if results.is_empty() {
        return Err(error("no usable results"));
    }
    Ok(results)
}

#[derive(Default)]
pub(super) struct ToolHooks {
    commands: BTreeMap<&'static str, Vec<(Option<PathBuf>, String)>>,
}

impl ToolHooks {
    pub(super) fn is_empty(&self) -> bool {
        self.commands.values().all(Vec::is_empty)
    }

    pub(super) fn load() -> io::Result<Self> {
        let config = crate::config::Config::load()?;
        let plugins = crate::mcp::plugins()?;
        let mut hooks = Self::default();
        for event in ["before_tool", "after_tool"] {
            let slots = hooks.commands.entry(event).or_default();
            for command in config.extension("hooks")[event]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                slots.push((None, command.into()));
            }
            for (name, plugin) in &plugins {
                if !crate::mcp::trusted(&config, name) {
                    continue;
                }
                for command in plugin.manifest["hooks"][event]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    slots.push((Some(plugin.root.clone()), command.into()));
                }
            }
        }
        Ok(hooks)
    }

    pub(super) fn run(
        &self,
        event: &str,
        tool: &str,
        workspace: &Path,
        failed: bool,
        deadline: Instant,
        cancellation: Option<&crate::cancellation::Cancellation>,
    ) -> io::Result<()> {
        for (root, script) in self.commands.get(event).into_iter().flatten() {
            let failed = if failed { "1" } else { "0" };
            let environment = [
                ("EIRENE_HOOK_EVENT", event),
                ("EIRENE_TOOL_NAME", tool),
                ("EIRENE_TOOL_FAILED", failed),
            ];
            let mut command = native_tools::isolated_with(
                workspace,
                false,
                root.as_slice(),
                &[],
                &environment,
                false,
            )?;
            #[cfg(unix)]
            command.args(["/bin/sh", "-c", script]);
            #[cfg(windows)]
            command.arg(crate::sandbox::powershell_path()?).args([
                "-NoLogo",
                "-NonInteractive",
                "-NoProfile",
                "-Command",
                script,
            ]);
            scheduler::checked_cancelled(
                &mut command,
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(120)),
                cancellation,
            )
            .map_err(|err| io::Error::new(err.kind(), format!("{event} hook failed: {err}")))?;
        }
        Ok(())
    }
}
