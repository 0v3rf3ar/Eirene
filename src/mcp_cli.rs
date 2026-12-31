//! The `eirene mcp` command line: adding, listing, inspecting, removing, and
//! signing in to MCP servers from the shell, mirroring Claude Code's `claude
//! mcp` workflow. Servers live in three scopes — local (this workspace,
//! private), project (the workspace's shared `.mcp.json`), and user (every
//! workspace) — and each command speaks the same language Claude Code does,
//! down to its messages.

use crate::config::Config;
use crate::mcp::extension_map;
use crate::routines::extensions;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

type Cli<T> = Result<T, String>;

/// The three configuration scopes, in Claude Code's precedence order: the
/// local scope overrides the project scope, which overrides the user scope.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Local,
    Project,
    User,
}

impl Scope {
    const ALL: [Scope; 3] = [Scope::Local, Scope::Project, Scope::User];

    /// The order `list` shows the scopes in, matching Claude's listing:
    /// user, project, local.
    const DISPLAY: [Scope; 3] = [Scope::User, Scope::Project, Scope::Local];

    fn parse(value: &str) -> Cli<Self> {
        match value {
            "local" => Ok(Scope::Local),
            "project" => Ok(Scope::Project),
            "user" => Ok(Scope::User),
            _ => Err(format!(
                "Invalid scope: {value}. Must be one of: local, user, project"
            )),
        }
    }

    /// The short name messages use: "local config", "user config", ...
    fn word(&self) -> &'static str {
        match self {
            Scope::Local => "local",
            Scope::Project => "project",
            Scope::User => "user",
        }
    }

    /// The `get` output's Scope line.
    fn label(&self) -> &'static str {
        match self {
            Scope::Local => "Local config (private to you in this project)",
            Scope::Project => "Project config (shared via .mcp.json)",
            Scope::User => "User config (available in all your projects)",
        }
    }

    /// Where the "not in this scope" messages point.
    fn place(&self) -> &'static str {
        match self {
            Scope::Local => "local config",
            Scope::Project => ".mcp.json",
            Scope::User => "user config",
        }
    }
}

/// One server found in one scope.
#[derive(Clone)]
struct Found {
    scope: Scope,
    definition: Value,
}

/// Run `eirene mcp ...` when the first argument claims it; `None` otherwise.
pub fn dispatch(args: &[std::ffi::OsString]) -> Option<u8> {
    if args.first().and_then(|arg| arg.to_str()) != Some("mcp") {
        return None;
    }
    Some(match run(&args[1..]) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    })
}

fn run(args: &[std::ffi::OsString]) -> Cli<u8> {
    let args: Vec<String> = args
        .iter()
        .map(|arg| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "arguments must be UTF-8".to_owned())
        })
        .collect::<Result<_, _>>()?;
    let Some(action) = args.first().map(String::as_str) else {
        print!("{MCP_HELP}");
        return Ok(0);
    };
    let rest = &args[1..];
    match action {
        "-h" | "--help" => {
            print!("{MCP_HELP}");
            Ok(0)
        }
        "help" => {
            let help = match rest.first().map(String::as_str) {
                Some("add") => ADD_HELP,
                Some("add-json") => ADD_JSON_HELP,
                Some("get") => GET_HELP,
                Some("list") => LIST_HELP,
                Some("login") => LOGIN_HELP,
                Some("logout") => LOGOUT_HELP,
                Some("remove") => REMOVE_HELP,
                _ => MCP_HELP,
            };
            print!("{help}");
            Ok(0)
        }
        "add" => add(rest),
        "add-json" => add_json(rest),
        "trust" | "revoke" if rest.len() == 1 => {
            let name = &rest[0];
            if action == "revoke" {
                extensions::trust::save(name, None, false).map_err(|e| e.to_string())?;
                println!("Native trust revoked");
                return Ok(0);
            }
            let cwd = workspace();
            let servers = extensions::available_servers(Some(&cwd)).map_err(|e| e.to_string())?;
            let (d, _) = servers.get(name).ok_or("Unknown MCP server")?;
            let (review, id) = extensions::trust::review(d, &cwd).map_err(|e| e.to_string())?;
            println!("{review}\n1 Trust and Enable | 2 Trust Only | Enter Cancel");
            let mut answer = String::new();
            io::stdin()
                .read_line(&mut answer)
                .map_err(|e| e.to_string())?;
            if matches!(answer.trim(), "1" | "2") {
                extensions::trust::save(name, Some(id), answer.trim() == "1")
                    .map_err(|e| e.to_string())?;
                println!("Native trust saved");
            }
            Ok(0)
        }
        "list" => list(),
        "get" => get(rest),
        "remove" => remove(rest),
        "login" => login(rest),
        "logout" => logout(rest),
        other => Err(format!("error: unknown command '{other}'")),
    }
}

fn workspace() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn config_file() -> Cli<PathBuf> {
    crate::sessions::data_dir()
        .map(|dir| dir.join("config.json"))
        .map_err(|error| error.to_string())
}

/// Where a scope's writes land, for the `File modified:` lines.
fn file_note(scope: Scope, workspace: &Path) -> Cli<String> {
    match scope {
        Scope::User => Ok(config_file()?.display().to_string()),
        Scope::Local => Ok(format!(
            "{} [project: {}]",
            config_file()?.display(),
            workspace.display()
        )),
        Scope::Project => Ok(workspace.join(".mcp.json").display().to_string()),
    }
}

fn user_servers() -> Cli<Value> {
    Config::load()
        .map(|config| config.extension("mcp_servers").clone())
        .map_err(|error| error.to_string())
}

fn local_servers(workspace: &Path) -> Cli<Value> {
    let key = extensions::workspace_key(workspace);
    Config::load()
        .map(|config| config.extension("workspace_mcp_servers")[key].clone())
        .map_err(|error| error.to_string())
}

fn project_servers(workspace: &Path) -> Value {
    fs::read_to_string(workspace.join(".mcp.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| json!({}))
}

fn scope_servers(scope: Scope, workspace: &Path) -> Cli<Value> {
    match scope {
        Scope::User => user_servers(),
        Scope::Local => local_servers(workspace),
        Scope::Project => Ok(project_servers(workspace)["mcpServers"].clone()),
    }
}

/// Every scope that names the server, in precedence order.
fn find(name: &str, workspace: &Path) -> Cli<Vec<Found>> {
    let mut found = Vec::new();
    for scope in Scope::ALL {
        let entry = &scope_servers(scope, workspace)?[name];
        if entry.is_object() {
            found.push(Found {
                scope,
                definition: entry.clone(),
            });
        }
    }
    Ok(found)
}

/// Every server name any scope configures, for the not-found messages.
fn configured_names(workspace: &Path) -> Cli<Vec<String>> {
    let mut names = Vec::new();
    for scope in Scope::ALL {
        for (name, _) in scope_servers(scope, workspace)?
            .as_object()
            .into_iter()
            .flatten()
        {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    names.sort();
    Ok(names)
}

/// Apply `edit` to the workspace's shared `.mcp.json`, creating the file (or
/// the `mcpServers` key) when missing.
fn edit_project_file(
    workspace: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, Value>) -> io::Result<()>,
) -> io::Result<()> {
    let path = workspace.join(".mcp.json");
    let mut root = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| json!({}));
    if root.get("mcpServers").is_none() {
        root["mcpServers"] = json!({});
    }
    edit(
        root["mcpServers"]
            .as_object_mut()
            .ok_or_else(|| io::Error::other("invalid .mcp.json"))?,
    )?;
    fs::write(
        &path,
        serde_json::to_vec_pretty(&root).map_err(io::Error::other)?,
    )
}

fn save(scope: Scope, workspace: &Path, name: &str, definition: &Value) -> Cli<()> {
    let result = match scope {
        Scope::User => Config::edit_extensions(|extensions| {
            extension_map(extensions, "mcp_servers")?.insert(name.to_owned(), definition.clone());
            Ok(())
        }),
        Scope::Local => {
            let key = extensions::workspace_key(workspace);
            Config::edit_extensions(|extensions| {
                let local = extension_map(extensions, "workspace_mcp_servers")?;
                local
                    .entry(key)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or_else(|| io::Error::other("invalid workspace MCP config"))?
                    .insert(name.to_owned(), definition.clone());
                Ok(())
            })
        }
        Scope::Project => edit_project_file(workspace, |map| {
            map.insert(name.to_owned(), definition.clone());
            Ok(())
        }),
    };
    result.map_err(|error| format!("MCP server {name} was not saved: {error}"))?;
    // Adding configuration never grants native execution.
    Config::edit_extensions(|extensions| {
        extension_map(extensions, "native_mcp_trust")?.remove(name);
        extension_map(extensions, "mcp_enabled")?.insert(name.to_owned(), json!(false));
        Ok(())
    })
    .map_err(|error| error.to_string())
}

fn delete(scope: Scope, workspace: &Path, name: &str) -> Cli<()> {
    let result = match scope {
        Scope::User => Config::edit_extensions(|extensions| {
            extension_map(extensions, "mcp_servers")?.remove(name);
            Ok(())
        }),
        Scope::Local => {
            let key = extensions::workspace_key(workspace);
            Config::edit_extensions(|extensions| {
                let local = extension_map(extensions, "workspace_mcp_servers")?;
                if let Some(entry) = local.get_mut(&key)
                    && let Some(map) = entry.as_object_mut()
                {
                    map.remove(name);
                }
                Ok(())
            })
        }
        Scope::Project => edit_project_file(workspace, |map| {
            map.remove(name);
            Ok(())
        }),
    };
    result.map_err(|error| error.to_string())
}

/// Bind a menu confirmation to the exact configuration the user saw.
pub(crate) struct Removal {
    name: String,
    entry: Found,
}

impl Removal {
    pub(crate) fn prepare(workspace: &Path, name: String) -> Cli<Self> {
        let entry = find(&name, workspace)?
            .into_iter()
            .next()
            .ok_or("Manage plugin-provided servers in /plugins.")?;
        Ok(Self { name, entry })
    }

    pub(crate) fn title(&self) -> String {
        format!(
            "Remove {} from {}?",
            crate::plain(&self.name),
            self.entry.scope.place()
        )
    }

    pub(crate) fn confirm(self, workspace: &Path) -> Cli<()> {
        let name = &self.name;
        if !find(name, workspace)?.first().is_some_and(|row| {
            row.scope == self.entry.scope && row.definition == self.entry.definition
        }) {
            return Err("Server configuration changed. Reopen /mcp to review it.".into());
        }
        delete(self.entry.scope, workspace, name)?;
        extensions::trust::save(name, None, false).map_err(|e| e.to_string())?;
        crate::mcp_oauth::forget(name).map_err(|e| e.to_string())
    }
}

fn valid_cli_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn invalid_name(name: &str) -> String {
    format!(
        "Invalid name {name}. Names can only contain letters, numbers, hyphens, and underscores."
    )
}

fn looks_like_url(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && !rest.is_empty()
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// The line `list` prints beside a server: its URL and transport, or the
/// command line that would start it.
fn display_target(definition: &Value) -> String {
    if let Some(url) = definition["url"].as_str() {
        let sse = definition["transport"].as_str() == Some("sse")
            || definition["type"].as_str() == Some("sse");
        let ws = definition["type"].as_str() == Some("ws");
        let label = if sse {
            "SSE"
        } else if ws {
            "WS"
        } else {
            "HTTP"
        };
        format!("{url} ({label})")
    } else if let Some(command) = definition["command"].as_str() {
        let args = definition["args"]
            .as_array()
            .map(|args| {
                args.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        format!("{command} {args}")
    } else {
        String::new()
    }
}

/// Probe servers four at a time so a long list cannot flood the machine.
fn probe_states(
    servers: &[(String, Value)],
    workspace: &Path,
) -> HashMap<String, io::Result<Vec<(String, String)>>> {
    let mut states = HashMap::new();
    for chunk in servers.chunks(4) {
        let workspace = workspace.to_path_buf();
        let handles = chunk
            .iter()
            .map(|(name, definition)| {
                let (name, definition) = (name.clone(), definition.clone());
                let workspace = workspace.clone();
                std::thread::spawn(move || {
                    (
                        name,
                        extensions::probe_server(&definition, &workspace, false),
                    )
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            let (name, result) = handle
                .join()
                .unwrap_or_else(|_| ("<probe>".to_owned(), Err(io::Error::other("probe failed"))));
            states.insert(name, result);
        }
    }
    states
}

/// The status a server row carries, with the failure detail when there is one.
fn state_text(
    definition: &Value,
    enabled: bool,
    probed: Option<&io::Result<Vec<(String, String)>>>,
) -> (String, Option<String>) {
    if definition["_native_trusted"] != true {
        return ("! Needs native trust".into(), None);
    }
    if !enabled {
        return ("⊘ Disabled (re-enable via /mcp)".to_owned(), None);
    }
    if definition["_plugin_untrusted"] == true {
        return ("! Needs trust".to_owned(), None);
    }
    match probed {
        Some(Ok(_)) => ("✔ Connected".to_owned(), None),
        Some(Err(error)) => {
            if definition["url"].is_string() && extensions::needs_sign_in(&error.to_string()) {
                ("! Needs authentication".to_owned(), None)
            } else {
                (
                    "✘ Failed to connect".to_owned(),
                    Some(crate::plain(&error.to_string())),
                )
            }
        }
        None => ("✘ Failed to connect".to_owned(), None),
    }
}

fn next_value(args: &[String], index: &mut usize, name: &str) -> Cli<String> {
    let value = args
        .get(*index)
        .cloned()
        .ok_or_else(|| format!("error: option '{name}' argument is missing"))?;
    *index += 1;
    Ok(value)
}

fn add(args: &[String]) -> Cli<u8> {
    if args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "-h" || arg == "--help")
    {
        print!("{ADD_HELP}");
        return Ok(0);
    }
    let mut scope_word = None;
    let mut transport_word = None;
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut cwd = None;
    let mut network = false;
    let mut env = Vec::new();
    let mut headers = Vec::new();
    let mut client_id = None;
    let mut positional = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].clone();
        index += 1;
        if after_separator {
            positional.push(arg);
            continue;
        }
        if arg == "--" {
            after_separator = true;
            continue;
        }
        if arg.len() > 1 && arg.starts_with('-') {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
            let mut value = || {
                let v = match inline {
                    Some(v) => v.to_owned(),
                    None if args.get(index).is_some_and(|v| !v.starts_with('-')) => {
                        next_value(args, &mut index, flag)?
                    }
                    None => return Err(format!("error: option '{flag}' argument is missing")),
                };
                if v.trim().is_empty() {
                    return Err(format!("error: empty value for '{flag}'"));
                }
                Ok(v)
            };
            match flag {
                "-s" | "--scope" => scope_word = Some(value()?),
                "-t" | "--transport" => transport_word = Some(value()?),
                "--client-id" => client_id = Some(value()?),
                "--cwd" => cwd = Some(value()?),
                "--read-path" => reads.push(value()?),
                "--write-path" => writes.push(value()?),
                "--network" if inline.is_none() => network = true,
                "-e" | "--env" | "-H" | "--header" => {
                    let (items, delimiter) = if matches!(flag, "-e" | "--env") {
                        (&mut env, '=')
                    } else {
                        (&mut headers, ':')
                    };
                    items.push(value()?);
                    while inline.is_none()
                        && args.get(index).is_some_and(|v| {
                            !v.starts_with('-') && v.contains(delimiter) && !looks_like_url(v)
                        })
                    {
                        items.push(args[index].clone());
                        index += 1;
                    }
                }
                other => return Err(format!("error: unknown option '{other}'")),
            }
            continue;
        }
        positional.push(arg);
    }
    let scope = Scope::parse(scope_word.as_deref().unwrap_or("local"))?;
    let transport = match transport_word.as_deref().unwrap_or("stdio") {
        "stdio" => "stdio",
        "sse" => "sse",
        "http" | "streamable-http" => "http",
        other => {
            return Err(format!(
                "Invalid transport type: {other}. Must be one of: stdio, sse, http (or streamable-http)"
            ));
        }
    };
    let name = positional
        .first()
        .ok_or("error: missing required argument 'name'")?;
    let target = positional
        .get(1)
        .ok_or("error: missing required argument 'commandOrUrl'")?;
    if !valid_cli_name(name) {
        return Err(invalid_name(name));
    }
    // Claude warns when a URL arrives without --transport: the server would
    // be launched as a stdio process, which never works.
    if transport_word.is_none() && looks_like_url(target) {
        eprintln!(
            "Warning: The command \"{target}\" looks like a URL, but is treated as a stdio server because --transport wasn't set."
        );
        eprintln!(
            "If this is an HTTP server, use: eirene mcp add --transport http {name} {target}"
        );
        eprintln!("If this is an SSE server, use: eirene mcp add --transport sse {name} {target}");
    }
    let command = &positional[1..];
    let command_line = format!("{} {}", command[0], command[1..].join(" "));
    let definition = match transport {
        "http" | "sse" => {
            if network
                || cwd.is_some()
                || !reads.is_empty()
                || !writes.is_empty()
                || !env.is_empty()
            {
                return Err("Environment, cwd, network and path options require stdio".into());
            }
            if positional.len() > 2 {
                return Err("Unexpected arguments after MCP URL".into());
            }
            let mut definition = json!({"type": transport, "url": target});
            if !headers.is_empty() {
                let mut map = serde_json::Map::new();
                for header in &headers {
                    let (key, value) = header.split_once(':').ok_or_else(|| {
                        format!(
                            "Invalid header format: \"{header}\". Expected format: \"Header-Name: value\""
                        )
                    })?;
                    if key.trim().is_empty() {
                        return Err(format!(
                            "Invalid header format: \"{header}\". Expected format: \"Header-Name: value\""
                        ));
                    }
                    map.insert(key.trim().to_owned(), json!(value.trim()));
                }
                definition["headers"] = Value::Object(map);
            }
            if let Some(client_id) = &client_id {
                definition["oauth"]["client_id"] = json!(client_id);
            }
            definition
        }
        _ => {
            let mut map = serde_json::Map::new();
            for pair in &env {
                let (key, value) = pair.split_once('=').ok_or_else(|| {
                    format!("Invalid environment variable: \"{pair}\". Expected KEY=value")
                })?;
                if key.is_empty()
                    || key.starts_with("EIRENE_HELPER_")
                    || !key.bytes().enumerate().all(|(i, b)| {
                        b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                    })
                {
                    return Err(format!(
                        "Invalid environment variable: \"{pair}\". Expected KEY=value"
                    ));
                }
                map.insert(key.to_owned(), json!(value));
            }
            if !headers.is_empty() || client_id.is_some() {
                return Err("Headers and client ID require HTTP or SSE".into());
            }
            let mut definition = json!({
                "type": "stdio",
                "command": command[0],
                "args": &command[1..],
                "env": Value::Object(map),
            });
            if network {
                definition["network"] = json!(true);
            }
            if let Some(path) = cwd {
                definition["cwd"] = json!(path);
            }
            if !reads.is_empty() {
                definition["read_paths"] = json!(reads);
            }
            if !writes.is_empty() {
                definition["write_paths"] = json!(writes);
            }
            definition
        }
    };
    let workspace = workspace();
    if find(name, &workspace)?
        .iter()
        .any(|found| found.scope == scope)
    {
        return Err(format!(
            "MCP server {name} already exists in {}",
            scope.place()
        ));
    }
    save(scope, &workspace, name, &definition)?;
    match transport {
        "http" => println!(
            "Added HTTP MCP server {name} with URL: {target} to {} config",
            scope.word()
        ),
        "sse" => println!(
            "Added SSE MCP server {name} with URL: {target} to {} config",
            scope.word()
        ),
        _ => println!(
            "Added stdio MCP server {name} with command: {command_line} to {} config",
            scope.word()
        ),
    }
    println!("File modified: {}", file_note(scope, &workspace)?);
    Ok(0)
}

fn add_json(args: &[String]) -> Cli<u8> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{ADD_JSON_HELP}");
        return Ok(0);
    }
    let mut scope_word = None;
    let mut positional = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].clone();
        index += 1;
        match arg.as_str() {
            "-s" | "--scope" => {
                scope_word = Some(next_value(args, &mut index, "--scope")?);
            }
            "--client-secret" => {}
            other if other.len() > 1 && other.starts_with('-') => {
                return Err(format!("error: unknown option '{other}'"));
            }
            _ => positional.push(arg),
        }
    }
    let name = positional
        .first()
        .ok_or("error: missing required argument 'name'")?;
    let json_arg = positional
        .get(1)
        .ok_or("error: missing required argument 'json'")?;
    if !valid_cli_name(name) {
        return Err(invalid_name(name));
    }
    let text = if json_arg == "-" {
        io::read_to_string(io::stdin())
            .map_err(|error| format!("Invalid configuration: {error}"))?
    } else {
        json_arg.clone()
    };
    let definition: Value = serde_json::from_str(&text).map_err(|_| {
        "Invalid configuration: not a JSON object. Check its quotes, commas and braces.".to_owned()
    })?;
    if !definition.is_object() {
        return Err(
            "Invalid configuration: not a JSON object. Check its quotes, commas and braces."
                .to_owned(),
        );
    }
    let transport = match definition["type"].as_str().unwrap_or("stdio") {
        "http" | "streamable-http" => "http",
        "sse" => "sse",
        "ws" => "ws",
        "stdio" => "stdio",
        other => {
            return Err(format!(
                "Invalid transport type: {other}. Must be one of: stdio, sse, http (or streamable-http)"
            ));
        }
    };
    match transport {
        "http" | "sse" | "ws" if definition["url"].as_str().is_none() => {
            return Err(
                "Invalid configuration: url: expected string, received undefined".to_owned(),
            );
        }
        "stdio" if definition["command"].as_str().is_none() => {
            return Err(
                "Invalid configuration: command: expected string, received undefined".to_owned(),
            );
        }
        _ => {}
    }
    let scope = Scope::parse(scope_word.as_deref().unwrap_or("local"))?;
    let workspace = workspace();
    if find(name, &workspace)?
        .iter()
        .any(|found| found.scope == scope)
    {
        return Err(format!(
            "MCP server {name} already exists in {}",
            scope.place()
        ));
    }
    save(scope, &workspace, name, &definition)?;
    let label = match transport {
        "http" => "HTTP",
        "sse" => "SSE",
        "stdio" => "stdio",
        _ => "ws",
    };
    println!("Added {label} MCP server {name} to {} config", scope.word());
    Ok(0)
}

fn list() -> Cli<u8> {
    let workspace = workspace();
    let servers = extensions::available_servers(Some(&workspace))
        .map_err(|error| format!("could not read MCP configuration: {error}"))?;
    // Group the names by scope the way Claude lists them: user, project,
    // local, then whatever the plugins provide.
    let mut groups: Vec<Vec<String>> = Vec::new();
    for scope in Scope::DISPLAY {
        let mut names = scope_servers(scope, &workspace)?
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, definition)| definition.is_object())
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        // A name defined in several scopes shows once, at its top scope.
        names.retain(|name| !groups.iter().flatten().any(|taken| taken == name));
        if !names.is_empty() {
            groups.push(names);
        }
    }
    let grouped: Vec<&String> = groups.iter().flatten().collect();
    let plugins = servers
        .keys()
        .filter(|name| !grouped.contains(name))
        .cloned()
        .collect::<Vec<_>>();
    if groups.is_empty() && plugins.is_empty() {
        println!("No MCP servers configured. Use `eirene mcp add` to add a server.");
        return Ok(0);
    }
    println!("Checking MCP server health…");
    println!();
    let eligible = servers
        .iter()
        .filter(|(_, (_, enabled))| *enabled)
        .map(|(name, (definition, _))| (name.clone(), definition.clone()))
        .collect::<Vec<_>>();
    let states = probe_states(&eligible, &workspace);
    for group in groups.into_iter().chain(std::iter::once(plugins)) {
        for name in group {
            let Some((definition, enabled)) = servers.get(&name) else {
                continue;
            };
            let (status, issue) =
                state_text(definition, *enabled, states.get(&name).filter(|_| *enabled));
            // Claude appends the failure detail to the list line.
            let line = match issue {
                Some(issue) => format!("{status} — {issue}"),
                None => status,
            };
            println!("{}: {} - {}", name, display_target(definition), line);
        }
    }
    Ok(0)
}

fn get(args: &[String]) -> Cli<u8> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{GET_HELP}");
        return Ok(0);
    }
    let name = args
        .first()
        .ok_or("error: missing required argument 'name'")?;
    let workspace = workspace();
    let Some(found) = find(name, &workspace)?.into_iter().next() else {
        let names = configured_names(&workspace)?;
        let detail = if names.is_empty() {
            String::new()
        } else {
            format!(" Configured servers: {}", names.join(", "))
        };
        return Err(format!("No MCP server named \"{name}\".{detail}"));
    };
    let rows = extensions::available_servers(Some(&workspace)).map_err(|e| e.to_string())?;
    let (definition, enabled) = rows.get(name).ok_or("Server not configured")?;
    let enabled = *enabled;
    let probed = if enabled && definition["_plugin_untrusted"] != true {
        Some(extensions::probe_server(definition, &workspace, false))
    } else {
        None
    };
    let (status, issue) = state_text(definition, enabled, probed.as_ref());
    println!("{name}:");
    println!("  Scope: {}", found.scope.label());
    println!("  Status: {status}");
    println!("  Execution: native host permissions after trust and enablement");
    if let Some(issue) = &issue {
        println!("  Issue: {issue}");
    }
    if let Some(url) = definition["url"].as_str() {
        println!("  Type: {}", definition["type"].as_str().unwrap_or("http"));
        println!("  URL: {url}");
    } else if let Some(command) = definition["command"].as_str() {
        println!("  Type: {}", definition["type"].as_str().unwrap_or("stdio"));
        println!("  Command: {command}");
        let args = definition["args"]
            .as_array()
            .map(|args| {
                args.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        if args.is_empty() {
            println!("  Args:");
        } else {
            println!("  Args: {args}");
        }
        if let Some(dir) = definition["cwd"].as_str() {
            println!("  Working directory: {dir}");
        }
        for key in definition["env"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
        {
            println!("  Environment: {key:?} (value concealed)");
        }
    } else {
        println!("  Type: {}", definition["type"].as_str().unwrap_or("stdio"));
    }
    println!();
    println!(
        "To remove this server, run: eirene mcp remove {name} -s {}",
        found.scope.word()
    );
    Ok(0)
}

fn remove(args: &[String]) -> Cli<u8> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{REMOVE_HELP}");
        return Ok(0);
    }
    let mut scope_word = None;
    let mut name = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].clone();
        index += 1;
        match arg.as_str() {
            "-s" | "--scope" => {
                scope_word = Some(next_value(args, &mut index, "--scope")?);
            }
            other if other.len() > 1 && other.starts_with('-') => {
                return Err(format!("error: unknown option '{other}'"));
            }
            _ => {
                if name.is_none() {
                    name = Some(arg);
                } else {
                    return Err(format!("error: unexpected argument '{arg}'"));
                }
            }
        }
    }
    let name = name.ok_or("error: missing required argument 'name'")?;
    let scope = scope_word.as_deref().map(Scope::parse).transpose()?;
    let workspace = workspace();
    let found = find(&name, &workspace)?;
    if found.is_empty() {
        let names = configured_names(&workspace)?;
        let detail = if names.is_empty() {
            String::new()
        } else {
            format!(" Configured servers: {}", names.join(", "))
        };
        return Err(format!("No MCP server named \"{name}\".{detail}"));
    }
    let target = match scope {
        Some(scope) => found
            .iter()
            .find(|found| found.scope == scope)
            .cloned()
            .ok_or_else(|| format!("No MCP server named \"{name}\" in {}", scope.place()))?,
        None => {
            if found.len() > 1 {
                let mut message = format!("MCP server \"{name}\" exists in multiple scopes:");
                for found in &found {
                    message.push_str(&format!(
                        "\n  - {} ({})",
                        found.scope.label(),
                        file_note(found.scope, &workspace)?
                    ));
                }
                message.push_str("\n\nTo remove from a specific scope, use:");
                for scope in Scope::ALL
                    .into_iter()
                    .filter(|scope| found.iter().any(|row| row.scope == *scope))
                {
                    message.push_str(&format!("\n  eirene mcp remove {name} -s {}", scope.word()));
                }
                return Err(message);
            }
            found.into_iter().next().expect("one scope holds it")
        }
    };
    delete(target.scope, &workspace, &name)?;
    // Drop the enabled flag too, unless another scope still names the server.
    if find(&name, &workspace)?.is_empty() {
        Config::edit_extensions(|extensions| {
            extension_map(extensions, "native_mcp_trust")?.remove(&name);
            extension_map(extensions, "mcp_enabled")?.remove(&name);
            Ok(())
        })
        .map_err(|error| error.to_string())?;
    }
    crate::mcp_oauth::forget(&name).map_err(|error| error.to_string())?;
    // Claude quotes the name only when it picked the scope itself.
    let label = if scope.is_none() {
        format!("\"{name}\"")
    } else {
        name.clone()
    };
    println!(
        "Removed MCP server {label} from {} config",
        target.scope.word()
    );
    println!("File modified: {}", file_note(target.scope, &workspace)?);
    Ok(0)
}

fn login(args: &[String]) -> Cli<u8> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{LOGIN_HELP}");
        return Ok(0);
    }
    let mut no_browser = false;
    let mut name = None;
    for arg in args {
        match arg.as_str() {
            "--no-browser" => no_browser = true,
            other if other.len() > 1 && other.starts_with('-') => {
                return Err(format!("error: unknown option '{other}'"));
            }
            _ => {
                if name.is_none() {
                    name = Some(arg.clone());
                } else {
                    return Err(format!("error: unexpected argument '{arg}'"));
                }
            }
        }
    }
    let name = name.ok_or("error: missing required argument 'name'")?;
    let workspace = workspace();
    let rows = extensions::servers(Some(&workspace)).map_err(|e| e.to_string())?;
    let definition = rows
        .get(&name)
        .ok_or("Trust and enable this MCP server first")?;
    if definition["url"].as_str().is_none() {
        return Err(format!(
            "\"{name}\" doesn't support OAuth login — it's only available for HTTP and SSE servers."
        ));
    }
    println!("Starting authentication for \"{name}\"…");
    let announce = |url: &str| {
        println!("Open this URL to sign in:\n{url}");
        if !no_browser {
            let _ = crate::browser::open(url);
        }
        Ok(())
    };
    crate::mcp_oauth::login(&name, definition, announce, || Ok(()))
        .map_err(|error| format!("Couldn't complete authentication for \"{name}\": {error}"))?;
    println!("Signed in to {name}.");
    Ok(0)
}

fn logout(args: &[String]) -> Cli<u8> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{LOGOUT_HELP}");
        return Ok(0);
    }
    let name = args
        .first()
        .ok_or("error: missing required argument 'name'")?;
    let workspace = workspace();
    let Some(found) = find(name, &workspace)?.into_iter().next() else {
        return Err(format!(
            "No MCP server named \"{name}\". Run `eirene mcp add` to add one."
        ));
    };
    if found.definition["url"].as_str().is_none() {
        return Err(format!(
            "\"{name}\" doesn't use OAuth — there are no stored credentials to clear."
        ));
    }
    crate::mcp_oauth::forget(name).map_err(|error| error.to_string())?;
    println!("Signed out of \"{name}\". Run `eirene mcp login {name}` to authenticate again.");
    Ok(0)
}

const MCP_HELP: &str = "Usage: eirene mcp [options] [command]

Configure and manage MCP servers

Options:
  -h, --help                            Display help for command

Commands:
  add [options] <name> <commandOrUrl> [args...]
      Add an MCP server
  trust <name>              Review native MCP permissions
  revoke <name>             Revoke trust and disable server
  add-json [options] <name> <json>
      Add an MCP server (stdio, SSE, HTTP, or WebSocket) with a JSON string,
      or - to read it from stdin
  get <name>
      Get details about an MCP server
  list
      List configured MCP servers
  login [options] <name>
      Authenticate with an MCP server (HTTP or SSE)
  logout <name>
      Clear stored OAuth credentials for an MCP server
  remove [options] <name>
      Remove an MCP server
";

const ADD_HELP: &str = "Usage: eirene mcp add [options] <name> <commandOrUrl> [args...]

Add an MCP server to eirene.

Examples:
  # Add HTTP server:
  eirene mcp add --transport http sentry https://mcp.sentry.dev/mcp

  # Add HTTP server with headers:
  eirene mcp add --transport http corridor https://app.corridor.dev/api/mcp --header \"Authorization: Bearer ...\"

  # Add stdio server with environment variables:
  eirene mcp add my-server -e API_KEY=xxx -- node ./my-server.js

  # Add stdio server with subprocess flags:
  eirene mcp add my-server -- my-command --some-flag arg1

Options:
  --client-id <clientId>       OAuth client ID for HTTP/SSE servers
  --cwd <path>                 Native working directory (stdio)
  --network                    Legacy setting, ignored by native MCP
  --read-path <path>           Legacy setting, ignored by native MCP
  --write-path <path>          Legacy setting, ignored by native MCP
                               Relative grants resolve from each workspace.
  -e, --env <env...>           Set environment variables (e.g. -e KEY=value)
  -H, --header <header...>     Set headers for HTTP/SSE servers, repeat for more
                               (e.g. -H \"X-Api-Key: abc123\")
  -h, --help                   Display help for command
  -s, --scope <scope>          Configuration scope (local, user, or project)
                               (default: \"local\")
  -t, --transport <transport>  Transport type (stdio, sse, http). Defaults to
                               stdio.
";

const ADD_JSON_HELP: &str = "Usage: eirene mcp add-json [options] <name> <json>

Add an MCP server (stdio, SSE, HTTP, or WebSocket) with a JSON string, or - to
read it from stdin

Options:
  -h, --help           Display help for command
  -s, --scope <scope>  Configuration scope (local, user, or project) (default:
                       \"local\")
";

const GET_HELP: &str = "Usage: eirene mcp get [options] <name>

Get details about an MCP server

Options:
  -h, --help  Display help for command
";

const LIST_HELP: &str = "Usage: eirene mcp list [options]

List configured MCP servers

Options:
  -h, --help  Display help for command
";

const REMOVE_HELP: &str = "Usage: eirene mcp remove [options] <name>

Remove an MCP server

Options:
  -h, --help           Display help for command
  -s, --scope <scope>  Configuration scope (local, user, or project); if not
                       set, removes it from whichever scope has it
";

const LOGIN_HELP: &str = "Usage: eirene mcp login [options] <name>

Authenticate with an MCP server (HTTP or SSE)

Options:
  -h, --help    Display help for command
  --no-browser  Print the authorization URL instead of opening a browser
";

const LOGOUT_HELP: &str = "Usage: eirene mcp logout [options] <name>

Clear stored OAuth credentials for an MCP server

Options:
  -h, --help  Display help for command
";
