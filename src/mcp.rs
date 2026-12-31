pub mod plugin_cli;
use crate::{config::Config, routines::extensions, sessions, storage};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

pub fn command_args(text: &str) -> Option<(&'static str, &str)> {
    let (command, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let command = command.strip_prefix('/')?;
    [
        ("mcp", "mcp"),
        ("skills", "skills"),
        ("skill", "skills"),
        ("plugins", "plugins"),
        ("plugin", "plugins"),
    ]
    .into_iter()
    .find(|(alias, _)| command.eq_ignore_ascii_case(alias))
    .map(|(_, name)| (name, args.trim()))
}

pub enum Event {
    CheckCancel,
    Notice {
        text: String,
        warning: bool,
    },
    Choice {
        title: String,
        review: Option<String>,
        options: Vec<Vec<String>>,
        selected: String,
        footer: String,
    },
    Text {
        title: String,
        secret: bool,
    },
    Popup {
        title: String,
        text: String,
        /// Optional structured payload for rich panel rendering; plain text
        /// stays available for headless and fallback display.
        detail: Option<Value>,
    },
    Data {
        data: Value,
    },
}

pub struct Bridge {
    workspace: PathBuf,
    command: String,
    args: String,
    mode: String,
    context: Value,
    responses: Option<(Vec<String>, Vec<String>)>,
}

impl Bridge {
    pub fn start(
        workspace: &Path,
        mode: &str,
        command: &str,
        args: &str,
        headless: Option<(&[String], &[String])>,
    ) -> io::Result<Self> {
        let mut bridge = Self::interactive_command(workspace, mode, command, args, Value::Null)?;
        bridge.responses = headless.map(|(choices, inputs)| (choices.to_vec(), inputs.to_vec()));
        Ok(bridge)
    }

    pub fn interactive_command(
        workspace: &Path,
        mode: &str,
        command: &str,
        args: &str,
        context: Value,
    ) -> io::Result<Self> {
        Ok(Self {
            workspace: workspace.canonicalize()?,
            command: command.into(),
            args: args.into(),
            mode: mode.into(),
            context,
            responses: None,
        })
    }

    pub fn skill_command(
        workspace: &Path,
        mode: &str,
        input: &str,
        session: &str,
        full_access: bool,
    ) -> io::Result<Self> {
        Self::interactive_command(
            workspace,
            mode,
            "skill-command",
            input,
            json!({"full_access":full_access,"session":session}),
        )
    }

    pub fn skill_catalog(_: &Path) -> Vec<(String, String)> {
        let commands = commands().unwrap_or_default();
        let mut counts = BTreeMap::new();
        for name in commands.keys() {
            let (_, slug) = name.split_once(':').expect("qualified command");
            *counts.entry(slug).or_insert(0) += 1;
        }
        commands
            .iter()
            .map(|(name, command)| {
                let (_, slug) = name.split_once(':').expect("qualified command");
                let short = format!("/{slug}");
                let name = if counts[slug] == 1 && !crate::tui::builtin_slash(&short) {
                    short
                } else {
                    name.clone()
                };
                (name, command.description.clone())
            })
            .collect()
    }

    pub fn interactive(
        self,
        mut event: impl FnMut(Event) + Send + 'static,
        finished: impl FnOnce(io::Result<()>) + Send + 'static,
    ) -> mpsc::Sender<Value> {
        let (send, receive) = mpsc::channel::<Value>();
        std::thread::spawn(move || {
            let result = self.dispatch(&mut |response| {
                if matches!(response, Event::CheckCancel) {
                    return match receive.try_recv() {
                        Ok(_) | Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "sign-in cancelled",
                        )),
                        Err(mpsc::TryRecvError::Empty) => Ok(None),
                    };
                }
                let wait = matches!(response, Event::Choice { .. } | Event::Text { .. });
                event(response);
                if wait {
                    Ok(receive
                        .recv()
                        .ok()
                        .and_then(|value| value["answer"].as_str().map(str::to_owned)))
                } else {
                    Ok(None)
                }
            });
            if self.command == "mcp"
                && matches!(
                    self.args.split_whitespace().next(),
                    Some("enable" | "trust")
                )
                && let Err(err) = &result
            {
                event(Event::Popup {
                    title: "MCP trust review".into(),
                    text: err.to_string(),
                    detail: None,
                });
                finished(Ok(()));
            } else {
                finished(result);
            }
        });
        send
    }

    pub fn headless(mut self, mut event: impl FnMut(Event)) -> io::Result<()> {
        if self.command == "mcp" && self.args.split_whitespace().next() == Some("login") {
            return Err(io::Error::other(
                "start MCP browser sign-in in the interactive terminal",
            ));
        }
        let (choices, inputs) = self.responses.take().unwrap_or_default();
        let mut choices = choices.into_iter();
        let mut inputs = inputs.into_iter();
        self.dispatch(&mut |response| {
            match response {
                Event::Choice {
                    title,
                    options,
                    review,
                    ..
                } => {
                    let title =
                        review.map_or_else(|| title.clone(), |text| format!("{title}\n{text}"));
                    if let Some(key) = choices.next() {
                        if options.iter().any(|row| row[0] == key) {
                            return Ok(Some(key));
                        }
                        return Err(io::Error::other(format!("invalid choice for {title}")));
                    }
                    event(Event::Notice {
                        text: format!(
                            "{title}\n{}",
                            options
                                .iter()
                                .map(|row| row.join(" "))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ),
                        warning: false,
                    });
                    event(Event::Data {
                        data: json!(
                            options
                                .iter()
                                .map(|row| json!({"key":row[0],"label":row[1],"details":row[2..]}))
                                .collect::<Vec<_>>()
                        ),
                    });
                }
                Event::Text {
                    title,
                    secret: false,
                } => {
                    return inputs.next().map(Some).ok_or_else(|| {
                        io::Error::other(format!("{title}: supply --command-input"))
                    });
                }
                Event::Text { secret: true, .. } => {
                    return Err(io::Error::other(
                        "enter credentials using the interactive interface",
                    ));
                }
                Event::CheckCancel => {}
                other => event(other),
            }
            Ok(None)
        })?;
        if choices.next().is_some() || inputs.next().is_some() {
            return Err(io::Error::other(
                "unused --choice or --command-input argument",
            ));
        }
        Ok(())
    }

    fn dispatch(&self, io: &mut dyn FnMut(Event) -> io::Result<Option<String>>) -> io::Result<()> {
        let (action, target) = self
            .args
            .split_once(char::is_whitespace)
            .unwrap_or((&self.args, ""));
        let target = target.trim();
        let err = |text: &str| io::Error::other(text.to_owned());
        match self.command.as_str() {
            "mcp" => {
                let servers = extensions::available_servers(Some(&self.workspace))?;
                let mut action = action.to_owned();
                let mut name = target.to_owned();
                if action.is_empty() {
                    let mut options = servers
                        .iter()
                        .map(|(key, (_, enabled))| {
                            row(
                                key,
                                &format!("{key} ({})", if *enabled { "on" } else { "off" }),
                                "",
                            )
                        })
                        .collect::<Vec<_>>();
                    // Selecting a server toggles it; removing one happens with
                    // the Delete key in the menu, and testing, signing in, or
                    // setting a header are automated from /status.
                    options.push(row(":add", "Add MCP server…", ""));
                    let Some(key) =
                        choose(io, "MCP servers — select to enable or disable", options)?
                    else {
                        return Ok(());
                    };
                    match key.as_str() {
                        ":add" => action = "add".into(),
                        _ => {
                            name = key;
                            action = if servers.get(&name).is_some_and(|(_, enabled)| *enabled) {
                                "disable"
                            } else {
                                "enable"
                            }
                            .into();
                        }
                    }
                }
                match action.as_str() {
                    "add" | "import" => {
                        let definition = if name.is_empty()
                            || (action == "add" && valid_name(&name))
                        {
                            let Some(value) = io(Event::Text {
                                title: format!(
                                    "MCP JSON for {}",
                                    if name.is_empty() { "server" } else { &name }
                                ),
                                secret: false,
                            })?
                            else {
                                return Ok(());
                            };
                            let definition: Value = serde_json::from_str(&value)?;
                            if !name.is_empty()
                                && (definition["command"].is_string()
                                    || definition["url"].is_string())
                            {
                                let mut object = serde_json::Map::new();
                                object.insert(name.clone(), definition);
                                Value::Object(object)
                            } else {
                                definition
                            }
                        } else if name.starts_with('{') {
                            serde_json::from_str(&name)?
                        } else if let Some((server, url)) = name.split_once(char::is_whitespace) {
                            if !valid_name(server) {
                                return Err(err("invalid MCP server name"));
                            }
                            let mut object = serde_json::Map::new();
                            object.insert(
                                server.into(),
                                json!({"url":url.trim(),"transport":"http"}),
                            );
                            Value::Object(object)
                        } else {
                            serde_json::from_slice(&fs::read(&name)?)?
                        };
                        let definitions = definition
                            .get("mcpServers")
                            .or_else(|| definition.get("mcp_servers"))
                            .unwrap_or(&definition);
                        let definitions = definitions
                            .as_object()
                            .filter(|rows| !rows.is_empty())
                            .ok_or_else(|| err("expected a map of MCP servers"))?;
                        if definitions.iter().any(|(key, value)| {
                            !valid_name(key)
                                || !(value["command"].is_string() || value["url"].is_string())
                        }) {
                            return Err(err("invalid MCP server declaration"));
                        }
                        Config::edit_extensions(|extensions| {
                            let rows = extension_map(extensions, "mcp_servers")?;
                            for (key, value) in definitions {
                                rows.insert(key.clone(), value.clone());
                            }
                            Ok(())
                        })?;
                        notice(io, "Saved MCP servers. Enable them in /mcp.")?;
                    }
                    "trust" | "revoke" | "enable" | "disable" | "test" | "login" | "token"
                    | "logout" | "remove" => {
                        let (definition, _) = servers
                            .get(&name)
                            .ok_or_else(|| err("MCP server not found"))?;
                        match action.as_str() {
                            "revoke" => {
                                extensions::trust::save(&name, None, false)?;
                                notice(io, "Native trust revoked")?;
                            }
                            "trust" | "enable"
                                if action == "trust" || definition["_native_trusted"] != true =>
                            {
                                let (review, id) =
                                    extensions::trust::review(definition, &self.workspace)?;
                                let choice = io(Event::Choice {
                                    title: "Trust this MCP server?".into(),
                                    review: Some(review),
                                    selected: "cancel".into(),
                                    footer: String::new(),
                                    options: vec![
                                        row("cancel", "Cancel", ""),
                                        row("enable", "Trust and Enable", ""),
                                        row("trust", "Trust Only", ""),
                                    ],
                                })?;
                                if let Some(choice @ ("enable" | "trust")) = choice.as_deref() {
                                    extensions::trust::save(&name, Some(id), choice == "enable")?;
                                }
                            }
                            "test" => {
                                let count = extensions::test_server(
                                    definition,
                                    &self.workspace,
                                    self.context["full_access"] == true && self.mode != "plan",
                                )?;
                                notice(io, format!("{name}: {count} tools available"))?;
                            }
                            "enable" | "disable" => {
                                if action == "enable" && definition["_plugin_untrusted"] == true {
                                    return Err(err(
                                        "trust and enable this plugin before using its MCP server",
                                    ));
                                }
                                toggle("mcp_enabled", &name, action == "enable")?;
                                if action == "disable" {
                                    notice(io, format!("{name}: disabled"))?;
                                }
                            }
                            "login" => {
                                extensions::trust::check(definition, &self.workspace)?;
                                if definition["_plugin_untrusted"] == true {
                                    return Err(err("trust the plugin before signing in"));
                                }
                                if choose(
                                    io,
                                    &format!("Start browser sign-in for {name}?"),
                                    vec![row("yes", "Sign in", ""), row("no", "Cancel", "")],
                                )?
                                .as_deref()
                                    != Some("yes")
                                {
                                    return Ok(());
                                }
                                let io = std::cell::RefCell::new(&mut *io);
                                crate::mcp_oauth::login(
                                    &name,
                                    definition,
                                    |url| {
                                        notice(
                                            *io.borrow_mut(),
                                            format!("Open this URL to sign in:\n{url}"),
                                        )
                                    },
                                    || io.borrow_mut()(Event::CheckCancel).map(drop),
                                )?;
                                notice(*io.borrow_mut(), format!("Signed in to {name}"))?;
                            }
                            "logout" => {
                                crate::mcp_oauth::forget(&name)?;
                                notice(io, format!("Removed OAuth credentials for {name}"))?;
                            }
                            "token" => {
                                if definition["_plugin"].is_string() {
                                    return Err(err(
                                        "configure plugin server authentication in its manifest",
                                    ));
                                }
                                let Some(token) = io(Event::Text {
                                    title: format!("Bearer token for {name}"),
                                    secret: true,
                                })?
                                else {
                                    return Ok(());
                                };
                                if token.is_empty() || token.contains(['\r', '\n']) {
                                    return Err(err("invalid bearer token"));
                                }
                                Config::edit_extensions(|extensions| {
                                    let row = extension_map(extensions, "mcp_servers")?
                                        .get_mut(&name)
                                        .ok_or_else(|| err("MCP server not found"))?;
                                    row["headers"]["Authorization"] =
                                        json!(format!("Bearer {token}"));
                                    Ok(())
                                })?;
                                crate::mcp_oauth::forget(&name)?;
                                notice(io, "MCP credentials saved")?;
                            }
                            _ => {
                                if definition["_plugin"].is_string() {
                                    return Err(err("manage plugin-provided servers in /plugins"));
                                }
                                if choose(
                                    io,
                                    &format!("Remove {name}?"),
                                    vec![row("no", "Keep server", ""), row("yes", "Remove", "")],
                                )?
                                .as_deref()
                                    == Some("yes")
                                {
                                    Config::edit_extensions(|extensions| {
                                        for key in
                                            ["mcp_servers", "mcp_enabled", "native_mcp_trust"]
                                        {
                                            extension_map(extensions, key)?.remove(&name);
                                        }
                                        Ok(())
                                    })?;
                                    crate::mcp_oauth::forget(&name)?;
                                    notice(io, format!("{name}: removed"))?;
                                }
                            }
                        }
                    }
                    _ => {
                        return Err(err(
                            "use /mcp [add | import | trust | revoke | test | login | token | logout | enable | disable | remove]",
                        ));
                    }
                }
            }
            "skills" => {
                if matches!(action, "add" | "install") {
                    let name = install(target, true)?;
                    notice(io, format!("Installed {name}"))?;
                } else if matches!(action, "enable" | "disable") {
                    if !extensions::skill_files()?.contains_key(target) {
                        return Err(err("skill is unavailable; check its plugin in /plugins"));
                    }
                    toggle_skill(target, action == "enable")?;
                    notice(io, format!("{target}: {}d", action))?;
                } else if action.is_empty() || action == "list" {
                    loop {
                        let config = Config::load()?;
                        let skills = extensions::skill_files()?;
                        let mut options = Vec::new();
                        if action.is_empty() {
                            options.push(row(
                                ":install",
                                "Install a skill",
                                "Local path or GitHub repository",
                            ));
                        }
                        for name in skills.keys() {
                            let enabled = skill_enabled(&config, name);
                            options.push(row(
                                name,
                                name,
                                if enabled {
                                    "Enabled · select to disable"
                                } else {
                                    "Disabled · select to enable"
                                },
                            ));
                        }
                        if action == "list" {
                            notice(
                                io,
                                options
                                    .iter()
                                    .map(|row| {
                                        format!(
                                            "{} · {}",
                                            row[1],
                                            row[2].split(" · ").next().unwrap_or_default()
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            )?;
                            break;
                        }
                        match choose(io, "Skills", options)?.as_deref() {
                            Some(":install") => {
                                if let Some(source) = io(Event::Text {
                                    title: "Skill source".into(),
                                    secret: false,
                                })? {
                                    notice(
                                        io,
                                        format!("Installed {}", install(source.trim(), true)?),
                                    )?;
                                }
                            }
                            Some(name) => toggle_skill(name, !skill_enabled(&config, name))?,
                            None => break,
                        }
                    }
                } else {
                    return Err(err(
                        "use /skills [install SOURCE | list | enable NAME | disable NAME]",
                    ));
                }
            }
            "plugins" => self.plugins(action, target, io)?,
            "skill-command" => {
                let (command, args) = self
                    .args
                    .split_once(char::is_whitespace)
                    .unwrap_or((&self.args, ""));
                let catalog = commands()?;
                let command = resolve_command(&catalog, command)
                    .ok_or_else(|| err("skill or plugin command is unavailable"))?;
                if catalog
                    .get("/ponytail:ponytail")
                    .is_some_and(|control| std::ptr::eq(control, command))
                    && let Some(plugin) = plugins()?.remove("ponytail")
                    && ponytail_runtime(&plugin)
                    && trusted(&Config::load()?, "ponytail")
                {
                    if self.mode == "plan" {
                        return Err(err("Ponytail mode controls require a normal turn"));
                    }
                    let session = self.context["session"]
                        .as_str()
                        .ok_or_else(|| err("Ponytail requires an active session"))?;
                    return notice(
                        io,
                        ponytail_command(&self.workspace, session, &plugin, args.trim())?,
                    );
                }
                let body;
                let content = match &command.source {
                    CommandSource::Markdown(path) => {
                        body = fs::read_to_string(path)?;
                        command_frontmatter(&body).1
                    }
                    CommandSource::Mcp(owner) => {
                        if !extensions::servers(Some(&self.workspace))?
                            .values()
                            .any(|server| server["_plugin"] == owner.as_str())
                        {
                            return Err(err(&format!(
                                "enable {owner}'s server with /mcp before using this command"
                            )));
                        }
                        if self.mode == "plan" {
                            return Err(err(
                                "MCP plugin commands require a normal turn; plan mode does not launch servers",
                            ));
                        }
                        body = format!(
                            "Use {owner}'s enabled MCP tools for the user's request. Use the actual available tool names and report any unavailable server."
                        );
                        &body
                    }
                };
                let instruction = if content.contains("$ARGUMENTS") {
                    content.replace("$ARGUMENTS", args)
                } else {
                    format!("{content}\n\nArguments: {args}")
                };
                io(Event::Data {
                    data: json!({"skill_prompt":instruction,"record_text":self.args}),
                })?;
            }
            _ => return Err(err("unknown extension command")),
        }
        if matches!(self.command.as_str(), "skills" | "plugins") {
            io(Event::Data {
                data: json!({"skill_catalog":Self::skill_catalog(&self.workspace)}),
            })?;
        }
        Ok(())
    }
}

fn row(key: &str, label: &str, detail: &str) -> Vec<String> {
    vec![key.into(), label.into(), detail.into()]
}

fn choose(
    io: &mut dyn FnMut(Event) -> io::Result<Option<String>>,
    title: &str,
    options: Vec<Vec<String>>,
) -> io::Result<Option<String>> {
    if options.is_empty() {
        return Ok(None);
    }
    io(Event::Choice {
        title: title.into(),
        review: None,
        options,
        selected: String::new(),
        footer: String::new(),
    })
}

fn notice(
    io: &mut dyn FnMut(Event) -> io::Result<Option<String>>,
    text: impl Into<String>,
) -> io::Result<()> {
    io(Event::Notice {
        text: text.into(),
        warning: false,
    })
    .map(drop)
}

pub(crate) fn extension_map<'a>(
    extensions: &'a mut serde_json::Map<String, Value>,
    name: &str,
) -> io::Result<&'a mut serde_json::Map<String, Value>> {
    extensions
        .entry(name)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| io::Error::other(format!("invalid {name} config")))
}

fn toggle(group: &str, name: &str, enabled: bool) -> io::Result<()> {
    Config::edit_extensions(|extensions| {
        extension_map(extensions, group)?.insert(name.into(), json!(enabled));
        Ok(())
    })
}

/// Set or clear a server's enabled flag; the /mcp menu and the CLI share it.
pub fn set_enabled(name: &str, enabled: bool) -> io::Result<()> {
    toggle("mcp_enabled", name, enabled)
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub struct Plugin {
    pub root: PathBuf,
    pub manifest: Value,
}

pub fn plugins() -> io::Result<BTreeMap<String, Plugin>> {
    let directory = sessions::data_dir()?.join("plugins");
    let mut plugins = BTreeMap::new();
    if !directory.is_dir() {
        return Ok(plugins);
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let root = entry.path().canonicalize()?;
        let Some(manifest) = [
            ".eirene-plugin.json",
            "plugin.json",
            ".claude-plugin/plugin.json",
            ".codex-plugin/plugin.json",
        ]
        .into_iter()
        .find_map(|path| fs::read(root.join(path)).ok()) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<Value>(&manifest) else {
            continue;
        };
        let fallback = entry.file_name();
        let name = manifest["name"]
            .as_str()
            .or_else(|| fallback.to_str())
            .unwrap_or_default();
        if valid_name(name) {
            plugins
                .entry(name.to_owned())
                .or_insert(Plugin { root, manifest });
        }
    }
    Ok(plugins)
}

pub(crate) fn skill_enabled(config: &Config, name: &str) -> bool {
    let (group, slug) = name.split_once('/').unwrap_or(("skill", name));
    let switches = config.extension("skills");
    switches[name]
        .as_bool()
        .unwrap_or_else(|| switches[format!("{group}:{slug}")] != false && switches[group] != false)
}

fn toggle_skill(name: &str, enabled: bool) -> io::Result<()> {
    let (group, slug) = name.split_once('/').unwrap_or(("skill", name));
    Config::edit_extensions(|extensions| {
        let skills = extension_map(extensions, "skills")?;
        skills.remove(&format!("{group}:{slug}"));
        skills.insert(name.into(), json!(enabled));
        Ok(())
    })
}

fn trust_plugin(name: &str, enable: bool) -> io::Result<()> {
    Config::edit_extensions(|extensions| {
        extension_map(extensions, "plugin_trust")?.insert(name.into(), json!(true));
        let plugins = extension_map(extensions, "plugins")?;
        if enable {
            plugins.insert(name.into(), json!(true));
        }
        if plugins.get(name) != Some(&Value::Bool(false)) {
            let qualified = format!("{name}/");
            let legacy = format!("{name}:");
            extension_map(extensions, "skills")?.retain(|key, _| {
                key != name && !key.starts_with(&qualified) && !key.starts_with(&legacy)
            });
        }
        Ok(())
    })
}

pub fn trusted(config: &Config, name: &str) -> bool {
    config.extension("plugin_trust")[name] == true && config.extension("plugins")[name] != false
}

enum CommandSource {
    Markdown(PathBuf),
    Mcp(String),
}

struct ExtensionCommand {
    description: String,
    source: CommandSource,
}

pub(crate) fn command_frontmatter(text: &str) -> (BTreeMap<String, String>, &str) {
    let mut lines = text.trim_start().split_inclusive('\n');
    let Some(header) = lines.next().filter(|line| line.trim_end() == "---") else {
        return (BTreeMap::new(), text);
    };
    let mut fields = BTreeMap::<String, String>::new();
    let mut multiline = None::<String>;
    let mut offset = text.len() - text.trim_start().len() + header.len();
    for line in lines {
        offset += line.len();
        let trimmed = line.trim();
        if matches!(trimmed, "---" | "...") {
            return (fields, text[offset..].trim());
        }
        if let Some(key) = &multiline
            && (line.starts_with([' ', '\t']) || trimmed.is_empty())
        {
            let value = fields.get_mut(key).expect("multiline field");
            if !trimmed.is_empty() {
                if !value.is_empty() {
                    value.push(' ');
                }
                value.push_str(trimmed);
            }
            continue;
        }
        multiline = None;
        if let Some((key, value)) = trimmed.split_once(':') {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
                multiline = Some(key.clone());
                fields.insert(key, String::new());
            } else {
                fields.insert(key, value.trim_matches(['\'', '"']).into());
            }
        }
    }
    (BTreeMap::new(), text)
}

fn insert_markdown_command(
    commands: &mut BTreeMap<String, ExtensionCommand>,
    group: &str,
    slug: &str,
    path: &Path,
) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let (fields, body) = command_frontmatter(&text);
    if fields
        .get("user-invocable")
        .is_some_and(|value| value.eq_ignore_ascii_case("false"))
    {
        return;
    }
    let description = fields
        .get("description")
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|line| {
                    !line.is_empty() && !line.starts_with(['#', '`']) && !line.starts_with("---")
                })
                .map(|line| line.chars().take(200).collect())
        })
        .unwrap_or_else(|| format!("{group} {slug}"));
    commands
        .entry(format!("/{group}:{slug}").to_ascii_lowercase())
        .or_insert(ExtensionCommand {
            description,
            source: CommandSource::Markdown(path.to_owned()),
        });
}

fn commands() -> io::Result<BTreeMap<String, ExtensionCommand>> {
    let config = Config::load()?;
    let mut commands = BTreeMap::new();
    for (name, path) in extensions::skill_files()? {
        let (group, slug) = name.split_once('/').unwrap_or(("skill", &name));
        if skill_enabled(&config, &name) {
            insert_markdown_command(&mut commands, group, slug, &path);
        }
    }
    for (name, plugin) in plugins()? {
        if !trusted(&config, &name) {
            continue;
        }
        for path in markdown(&plugin, "commands") {
            if let Some(slug) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .filter(|slug| valid_name(slug))
            {
                insert_markdown_command(&mut commands, &name, slug, &path);
            }
        }
        if plugin.manifest["mcp_servers"]
            .as_object()
            .is_some_and(|servers| !servers.is_empty())
            && markdown(&plugin, "skills").is_empty()
            && markdown(&plugin, "commands").is_empty()
        {
            let description = plugin.manifest["description"]
                .as_str()
                .filter(|text| !text.is_empty())
                .map_or_else(|| format!("Use {name}"), str::to_owned);
            commands
                .entry(format!("/{name}:{name}").to_ascii_lowercase())
                .or_insert(ExtensionCommand {
                    description,
                    source: CommandSource::Mcp(name),
                });
        }
    }
    Ok(commands)
}

fn resolve_command<'a>(
    commands: &'a BTreeMap<String, ExtensionCommand>,
    name: &str,
) -> Option<&'a ExtensionCommand> {
    let name = name.to_ascii_lowercase();
    let slug = name.strip_prefix('/')?;
    if slug.contains([':', '/']) {
        return commands.get(&format!("/{}", slug.replacen('/', ":", 1)));
    }
    if crate::tui::builtin_slash(&name) {
        return None;
    }
    let mut matches = commands.iter().filter_map(|(key, entry)| {
        (key.split_once(':').is_some_and(|(_, leaf)| leaf == slug)).then_some(entry)
    });
    let entry = matches.next()?;
    matches.next().is_none().then_some(entry)
}

pub fn markdown(plugin: &Plugin, field: &str) -> Vec<PathBuf> {
    plugin.manifest[field]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| {
            let path = plugin.root.join(value.as_str()?).canonicalize().ok()?;
            (path.starts_with(&plugin.root)
                && path.is_file()
                && path.extension().is_some_and(|ext| ext == "md"))
            .then_some(path)
        })
        .collect()
}

impl Bridge {
    fn plugins(
        &self,
        action: &str,
        target: &str,
        io: &mut dyn FnMut(Event) -> io::Result<Option<String>>,
    ) -> io::Result<()> {
        if action.is_empty() {
            loop {
                let Some(section) = choose(
                    io,
                    "Plugins",
                    vec![
                        row(
                            "discover",
                            "Discover",
                            "Browse bundled and marketplace plugins",
                        ),
                        row("search", "Search", "Find a plugin by name or description"),
                        row(
                            "installed",
                            "Installed",
                            "Enable, disable, update, or uninstall",
                        ),
                        row(
                            "add-market",
                            "Add marketplace",
                            "Local catalog or Git repository",
                        ),
                        row(
                            "markets",
                            "Marketplaces",
                            "List and refresh catalog sources",
                        ),
                    ],
                )?
                else {
                    return Ok(());
                };
                match section.as_str() {
                    "add-market" => {
                        if let Some(source) = io(Event::Text {
                            title: "Marketplace source".into(),
                            secret: false,
                        })? {
                            notice(io, crate::marketplace::manage("add", source.trim())?)?;
                        }
                    }
                    "markets" => {
                        notice(io, crate::marketplace::list()?)?;
                        if choose(io, "Marketplaces", vec![row("refresh", "Refresh all", "")])?
                            .is_some()
                        {
                            notice(io, crate::marketplace::manage("update", "")?)?;
                        }
                    }
                    "search" => {
                        if let Some(query) = io(Event::Text {
                            title: "Plugin name or description".into(),
                            secret: false,
                        })? {
                            self.plugins("discover", query.trim(), io)?;
                        }
                    }
                    _ => self.plugins(&section, "", io)?,
                }
            }
        }
        if action == "discover" || action == "install" && target.is_empty() {
            let installed = plugins()?;
            let query = target.to_lowercase();
            let mut entries = crate::marketplace::entries()?;
            if !query.is_empty() {
                entries.retain(|(id, description)| {
                    id.to_lowercase().contains(&query)
                        || description.to_lowercase().contains(&query)
                });
                if entries.is_empty() {
                    return notice(io, "No marketplace plugins match the search.");
                }
            }
            if entries.is_empty() {
                return notice(
                    io,
                    "No marketplace plugins available. Add a source in /plugins.",
                );
            }
            if let Some(target) = choose(
                io,
                "Discover plugins",
                entries
                    .into_iter()
                    .map(|(id, description)| {
                        let installed = id
                            .split_once('@')
                            .is_some_and(|(name, _)| installed.contains_key(name));
                        row(&id, &id, if installed { "Installed" } else { &description })
                    })
                    .collect(),
            )? && choose(io, &target, vec![row("install", "Install plugin", "")])?.is_some()
            {
                let name = install(&target, false)?;
                notice(io, format!("Installed {name}"))?;
                self.plugins("enable", &name, io)?;
            }
            return Ok(());
        }
        if action == "marketplace" {
            let (action, value) = target
                .split_once(char::is_whitespace)
                .unwrap_or((target, ""));
            return notice(io, crate::marketplace::manage(action, value.trim())?);
        }
        if action == "browse" {
            return notice(io, crate::marketplace::browse()?);
        }
        if action == "install" {
            let name = install(target, false)?;
            return notice(
                io,
                format!("Installed {name}. Trust it in /plugins to activate it."),
            );
        }
        let config = Config::load()?;
        let plugins = plugins()?;
        let state = |name: &str| {
            if trusted(&config, name) {
                "enabled"
            } else if config.extension("plugins")[name] == false {
                "disabled"
            } else {
                "untrusted"
            }
        };
        if action == "list" || (action == "installed" && plugins.is_empty()) {
            let mut rows = plugins
                .keys()
                .map(|name| format!("{name}: {}", state(name)))
                .collect::<Vec<_>>();
            if action == "list" && !plugins.contains_key(crate::bundled_skills::NAME) {
                rows.push(format!(
                    "{}: available to install",
                    crate::bundled_skills::NAME
                ));
            }
            return notice(
                io,
                if rows.is_empty() {
                    "no plugins installed".into()
                } else {
                    rows.join("\n")
                },
            );
        }
        let mut target = target.to_owned();
        let action = if action == "installed" {
            let Some(name) = choose(
                io,
                "Installed plugins",
                plugins
                    .keys()
                    .map(|name| row(name, name, state(name)))
                    .collect(),
            )?
            else {
                return Ok(());
            };
            target = name;
            let Some(action) = choose(
                io,
                &target,
                vec![
                    row("inspect", "Inspect", ""),
                    row("update", "Update", ""),
                    row("trust", "Trust", ""),
                    row("untrust", "Revoke trust", ""),
                    if state(&target) == "enabled" {
                        row("disable", "Disable", "")
                    } else {
                        row(
                            "enable",
                            "Enable",
                            if config.extension("plugin_trust")[&target] == true {
                                ""
                            } else {
                                "Review trust first"
                            },
                        )
                    },
                    row("uninstall", "Uninstall", ""),
                ],
            )?
            else {
                return Ok(());
            };
            action
        } else {
            action.to_owned()
        };
        if action == "update" {
            let mut rows = Vec::new();
            for (name, plugin) in plugins
                .iter()
                .filter(|(name, _)| target.is_empty() || *name == &target)
            {
                let source = plugin.manifest["install_source"]
                    .as_str()
                    .or_else(|| plugin.manifest["source"].as_str());
                let result = match source {
                    Some(source) => install_bundle(source, false, Some(name)),
                    None => Err(io::Error::other("no saved install source")),
                };
                match result {
                    Ok((_, false)) => rows.push(format!("{name} is already up to date")),
                    Ok((_, true)) => rows.push(format!(
                        "{name}: updated; review and trust the new bundle before enabling it"
                    )),
                    Err(err) if target.is_empty() => rows.push(format!("{name}: {err}")),
                    Err(err) => return Err(err),
                }
            }
            if rows.is_empty() {
                return Err(io::Error::other("no matching plugin installed"));
            }
            return notice(io, rows.join("\n"));
        }
        if let Some((name, _)) = target.split_once('@')
            && plugins
                .get(name)
                .is_some_and(|plugin| plugin.manifest["install_source"] == target)
        {
            target = name.to_owned();
        }
        let plugin = plugins
            .get(&target)
            .ok_or_else(|| io::Error::other("plugin not found"))?;
        match action.as_str() {
            "inspect" | "doctor" => notice(
                io,
                format!("{target} · {}\n{}", state(&target), plugin.root.display()),
            ),
            "trust" => {
                if choose(
                    io,
                    &format!("Trust {target}?"),
                    vec![
                        row("no", "Cancel", ""),
                        row("yes", "Trust plugin scripts and connectors", ""),
                    ],
                )?
                .as_deref()
                    == Some("yes")
                {
                    trust_plugin(&target, false)?;
                }
                Ok(())
            }
            "untrust" => toggle("plugin_trust", &target, false),
            "enable" => {
                if config.extension("plugin_trust")[&target] != true
                    && choose(
                        io,
                        &format!("Enable {target}?"),
                        vec![
                            row("no", "Cancel", ""),
                            row(
                                "yes",
                                "Trust and enable",
                                "Allow this plugin's scripts and connectors",
                            ),
                        ],
                    )?
                    .as_deref()
                        != Some("yes")
                {
                    return Ok(());
                }
                trust_plugin(&target, true)?;
                notice(io, format!("{target}: enabled"))
            }
            "disable" => {
                toggle("plugins", &target, false)?;
                notice(io, format!("{target}: disabled"))
            }
            "uninstall" => {
                if choose(
                    io,
                    &format!("Uninstall {target}?"),
                    vec![row("no", "Keep plugin", ""), row("yes", "Uninstall", "")],
                )?
                .as_deref()
                    == Some("yes")
                {
                    toggle("plugin_trust", &target, false)?;
                    fs::remove_dir_all(&plugin.root)?;
                }
                Ok(())
            }
            _ => Err(io::Error::other(
                "use /plugins [install | list | inspect | trust | untrust | enable | disable | uninstall]",
            )),
        }
    }
}

fn install(source: &str, skill: bool) -> io::Result<String> {
    install_bundle(source, skill, None).map(|(name, _)| name)
}

fn install_bundle(source: &str, skill: bool, update: Option<&str>) -> io::Result<(String, bool)> {
    if source.trim().is_empty() {
        return Err(io::Error::other(
            "supply a local bundle or owner/repository",
        ));
    }
    let home = sessions::data_dir()?;
    let directory = home.join(if skill { "skills" } else { "plugins" });
    fs::create_dir_all(&directory)?;
    let directory = directory.canonicalize()?;
    let staging = directory.join(format!(".install-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging)?;
    let result = (|| {
        let path = sessions::expand_home(source.into())?;
        let local = path.canonicalize().ok();
        let clone = staging.join("source");
        let bundle = staging.join("bundle");
        let catalog = if !skill && crate::bundled_skills::matches(source) {
            Some(crate::bundled_skills::stage(&staging)?)
        } else if local.is_none()
            || (!skill
                && source
                    .split_once('@')
                    .is_some_and(|(name, market)| valid_name(name) && valid_name(market)))
        {
            crate::marketplace::resolve(source, &staging)?
        } else {
            None
        };
        let (path, fallback, install_source, entry) = if let Some((path, entry, source)) = catalog {
            let name = entry["name"].as_str().unwrap_or_default().to_owned();
            (path, name, source, Some(entry))
        } else if let Some(path) = local {
            let name = path
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| valid_name(name))
                .ok_or_else(|| io::Error::other("invalid bundle name"))?
                .to_owned();
            let source = path.to_string_lossy().to_string();
            (path, name, source, None)
        } else {
            let parts = source.split('/').collect::<Vec<_>>();
            if parts.len() < 2 || !parts.iter().all(|name| valid_name(name)) {
                return Err(io::Error::other(
                    "expected a local directory or GitHub owner/repository",
                ));
            }
            crate::marketplace::clone_source(
                &format!("{}/{}", parts[0], parts[1]),
                "",
                "",
                &clone,
            )?;
            let root = clone.canonicalize()?;
            let selected = parts[2..]
                .iter()
                .fold(clone, |path, part| path.join(part))
                .canonicalize()?;
            if !selected.starts_with(&root) {
                return Err(io::Error::other("bundle path leaves the repository"));
            }
            (
                selected,
                parts.last().unwrap().to_string(),
                source.to_owned(),
                None,
            )
        };
        fn copy(src: &Path, dst: &Path) -> io::Result<()> {
            let metadata = fs::symlink_metadata(src)?;
            if metadata.is_file() {
                fs::copy(src, dst)?;
            } else if metadata.is_dir() {
                fs::create_dir(dst)?;
                for entry in fs::read_dir(src)? {
                    let entry = entry?;
                    if entry.file_name() == ".git" {
                        continue;
                    }
                    copy(&entry.path(), &dst.join(entry.file_name()))?;
                }
            } else {
                return Err(io::Error::other(
                    "bundles may only contain regular files and directories",
                ));
            }
            Ok(())
        }
        if staging.starts_with(&path) {
            return Err(io::Error::other(
                "bundle contains the installation directory",
            ));
        }
        if skill && path.is_file() {
            fs::create_dir(&bundle)?;
            copy(&path, &bundle.join("SKILL.md"))?;
        } else {
            copy(&path, &bundle)?;
        }
        if skill {
            if directory.join(&fallback).exists() {
                return Err(io::Error::other("skill is already installed"));
            }
            fs::rename(&bundle, directory.join(&fallback))?;
            return Ok((fallback, true));
        }
        let mut manifest = [
            ".eirene-plugin.json",
            "plugin.json",
            ".claude-plugin/plugin.json",
            ".codex-plugin/plugin.json",
        ]
        .into_iter()
        .find_map(|path| fs::read(bundle.join(path)).ok())
        .map(|bytes| serde_json::from_slice::<Value>(&bytes))
        .transpose()?
        .unwrap_or_else(|| json!({}));
        let manifest_fields = manifest
            .as_object_mut()
            .ok_or_else(|| io::Error::other("plugin manifest must be an object"))?;
        if let Some(entry) = entry.as_ref().and_then(Value::as_object) {
            for (key, value) in entry.iter().filter(|(key, _)| key.as_str() != "source") {
                manifest_fields.insert(key.clone(), value.clone());
            }
        }
        let name = manifest_fields
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&fallback)
            .to_owned();
        if !valid_name(&name) || update.is_some_and(|old| old != name) {
            return Err(io::Error::other("plugin name changed or is invalid"));
        }
        manifest_fields.insert("name".into(), json!(name));
        manifest_fields.insert("install_source".into(), json!(install_source));
        normalize_manifest(&bundle, manifest_fields)?;
        storage::replace(
            &bundle.join(".eirene-plugin.json"),
            &serde_json::to_vec_pretty(&manifest)?,
            || Ok(()),
        )?;
        let target = directory.join(&name);
        let lock = storage::private_file()
            .create(true)
            .open(directory.join(".install.lock"))?;
        lock.try_lock()?;
        if update.is_none() && target.exists() {
            return Err(io::Error::other("plugin is already installed"));
        }
        if update.is_some() && !target.is_dir() {
            return Err(io::Error::other("installed plugin is missing"));
        }
        if update.is_some() && crate::marketplace::same_tree(&bundle, &target)? {
            return Ok((name, false));
        }
        crate::marketplace::replace_tree(&bundle, &target, &directory, || {
            toggle("plugin_trust", &name, false)
        })?;
        Ok((name, true))
    })();
    let _ = fs::remove_dir_all(staging);
    result
}

fn normalize_manifest(
    bundle: &Path,
    manifest: &mut serde_json::Map<String, Value>,
) -> io::Result<()> {
    fn markdown_files(
        root: &Path,
        path: &Path,
        depth: u8,
        output: &mut Vec<Value>,
    ) -> io::Result<()> {
        if depth > 16 || output.len() >= 1024 {
            return Err(io::Error::other("plugin component limit exceeded"));
        }
        if !path.exists() {
            return Ok(());
        }
        let path = path.canonicalize()?;
        if !path.starts_with(root) {
            return Err(io::Error::other("plugin component leaves its bundle"));
        }
        if path.is_dir() {
            for entry in fs::read_dir(path)? {
                markdown_files(root, &entry?.path(), depth + 1, output)?;
            }
        } else if path.extension().is_some_and(|ext| ext == "md") {
            output.push(json!(path.strip_prefix(root).map_err(io::Error::other)?));
        }
        Ok(())
    }
    let root = bundle.canonicalize()?;
    for key in ["skills", "commands", "agents"] {
        let values = match manifest.get(key) {
            Some(Value::Array(rows)) => rows.iter().filter_map(Value::as_str).collect::<Vec<_>>(),
            Some(Value::String(path)) => vec![path.as_str()],
            _ => vec![key],
        };
        let mut files = Vec::new();
        for path in values {
            markdown_files(&root, &root.join(path), 0, &mut files)?;
        }
        files.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        files.dedup();
        manifest.insert(key.into(), Value::Array(files));
    }
    if !manifest.contains_key("lifecycle")
        && let Ok(bytes) = fs::read(bundle.join("hooks/hooks.json"))
    {
        let raw: Value = serde_json::from_slice(&bytes)?;
        let mut lifecycle = serde_json::Map::new();
        for event in ["SessionStart", "UserPromptSubmit"] {
            let mut rows = Vec::new();
            for group in raw["hooks"][event].as_array().into_iter().flatten() {
                for hook in group["hooks"].as_array().into_iter().flatten() {
                    if hook["type"] == "command"
                        && let Some(command) = hook["command"].as_str()
                    {
                        rows.push(json!({"command":command,"matcher":group["matcher"],"timeout":hook["timeout"]}));
                    }
                }
            }
            lifecycle.insert(event.into(), Value::Array(rows));
        }
        manifest.insert("lifecycle".into(), Value::Object(lifecycle));
    }
    if !manifest.contains_key("mcp_servers")
        && let Ok(bytes) = fs::read(bundle.join(".mcp.json"))
    {
        let raw: Value = serde_json::from_slice(&bytes)?;
        manifest.insert(
            "mcp_servers".into(),
            raw.get("mcpServers").cloned().unwrap_or(raw),
        );
    }
    Ok(())
}

fn ponytail_runtime(plugin: &Plugin) -> bool {
    plugin.root.join("hooks/ponytail-instructions.js").is_file()
}

fn ponytail_command(
    workspace: &Path,
    session: &str,
    plugin: &Plugin,
    args: &str,
) -> io::Result<String> {
    let words: Vec<_> = args.split_whitespace().collect();
    if words.as_slice() == ["help"] {
        return Ok("Use /ponytail [lite|full|ultra|off] or /ponytail default LEVEL.".into());
    }
    let valid_mode = |mode: &str| matches!(mode, "lite" | "full" | "ultra" | "off");
    let prompt = match words.as_slice() {
        [] => String::new(),
        [mode] | ["default", mode] if valid_mode(mode) => format!("/ponytail {args}"),
        _ => {
            return Err(io::Error::other(
                "use /ponytail [lite|full|ultra|off|help] or /ponytail default LEVEL",
            ));
        }
    };
    let (data, settings) = plugin_hook_dirs("ponytail", session, true)?;
    let mut result = String::new();
    plugin_hooks(
        workspace,
        session,
        &prompt,
        plugin,
        (&data, &settings),
        true,
        &mut result,
    )?;
    if let ["default", mode] = words.as_slice() {
        let saved: Value =
            serde_json::from_slice(&fs::read(settings.join("ponytail/config.json"))?)?;
        if saved["defaultMode"].as_str() != Some(mode) {
            return Err(io::Error::other("Ponytail did not save its default mode"));
        }
        return Ok(format!("Ponytail default: {mode}"));
    }
    let active = ponytail_mode(&data)?;
    if let [mode] = words.as_slice()
        && *mode != active
    {
        return Err(io::Error::other("Ponytail did not change its session mode"));
    }
    Ok(format!("Ponytail mode: {active}"))
}

fn ponytail_mode(data: &Path) -> io::Result<String> {
    match fs::read_to_string(data.join(".ponytail-active")) {
        Ok(mode) if matches!(mode.trim(), "lite" | "full" | "ultra" | "review" | "off") => {
            Ok(mode.trim().into())
        }
        Ok(_) => Err(io::Error::other("Ponytail saved an invalid session mode")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok("off".into()),
        Err(error) => Err(error),
    }
}

fn plugin_hook_dirs(name: &str, session: &str, ponytail: bool) -> io::Result<(PathBuf, PathBuf)> {
    let root = sessions::data_dir()?.join("plugin-data").join(name);
    let data = root.join(session);
    let settings = if ponytail {
        root.join("config")
    } else {
        data.clone()
    };
    fs::create_dir_all(&data)?;
    fs::create_dir_all(&settings)?;
    Ok((data, settings))
}

pub fn prompt_hooks(
    workspace: &Path,
    session: &str,
    prompt: &str,
    notice: impl Fn(String),
) -> io::Result<String> {
    let config = Config::load()?;
    let mut context = String::new();
    for (name, plugin) in plugins()? {
        if !trusted(&config, &name) || !plugin.manifest["lifecycle"].is_object() {
            continue;
        }
        let ponytail = name == "ponytail" && ponytail_runtime(&plugin);
        let (data, settings) = plugin_hook_dirs(&name, session, ponytail)?;
        if let Err(error) = plugin_hooks(
            workspace,
            session,
            prompt,
            &plugin,
            (&data, &settings),
            ponytail,
            &mut context,
        ) {
            if error.kind() == io::ErrorKind::PermissionDenied {
                return Err(error);
            }
            notice(format!("{name}: {error}"));
            continue;
        }
        if ponytail {
            let mode = ponytail_mode(&data)?;
            if mode != "off" {
                let script = format!(
                    r#"node -e 'process.stdout.write(require(process.env.PLUGIN_ROOT + "/hooks/ponytail-instructions.js").getPonytailInstructions("{mode}"))'"#
                );
                match extensions::run_hook(
                    workspace,
                    &plugin.root,
                    (&data, &settings),
                    &script,
                    "",
                    Duration::from_secs(10),
                ) {
                    Ok(rules) if !rules.trim().is_empty() => {
                        context.push_str(&format!("\n\n# Ponytail ({mode})\n{rules}"));
                    }
                    Ok(_) => notice("ponytail: the active mode returned no instructions".into()),
                    Err(error) => notice(format!("ponytail: {error}")),
                }
            }
        }
    }
    Ok(context)
}

fn plugin_hooks(
    workspace: &Path,
    session: &str,
    prompt: &str,
    plugin: &Plugin,
    paths @ (data, _): (&Path, &Path),
    ponytail: bool,
    context: &mut String,
) -> io::Result<()> {
    let cached = data.join(".eirene-session-start");
    for event in ["SessionStart", "UserPromptSubmit"] {
        if event == "SessionStart"
            && let Ok(text) = fs::read_to_string(&cached)
        {
            if !ponytail {
                context.push_str(&text);
            }
            continue;
        }
        let mut additional = String::new();
        for hook in plugin.manifest["lifecycle"][event]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(script) = hook["command"].as_str() else {
                continue;
            };
            if event == "SessionStart"
                && hook["matcher"].as_str().is_some_and(|pattern| {
                    !regex::Regex::new(pattern).is_ok_and(|re| re.is_match("startup"))
                })
            {
                continue;
            }
            let payload = json!({"session_id":session,"cwd":workspace,"hook_event_name":event,"source":"startup","prompt":prompt}).to_string();
            let output = extensions::run_hook(
                workspace,
                &plugin.root,
                paths,
                script,
                &payload,
                Duration::from_secs(hook["timeout"].as_u64().unwrap_or(30).clamp(1, 120)),
            )
            .map_err(|error| io::Error::new(error.kind(), format!("{event} hook: {error}")))?;
            if let Ok(row) = serde_json::from_str::<Value>(&output) {
                if row["continue"] == false || row["decision"] == "block" {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "{}: {}",
                            plugin.manifest["name"].as_str().unwrap_or("Plugin"),
                            row["stopReason"]
                                .as_str()
                                .or(row["reason"].as_str())
                                .unwrap_or("prompt blocked by plugin hook")
                        ),
                    ));
                }
                if !ponytail
                    && let Some(text) = row["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .or(row["additionalContext"].as_str())
                {
                    additional.push_str(&format!("\n\n{text}"));
                }
            } else if !ponytail && !output.is_empty() {
                additional.push_str(&format!("\n\n{output}"));
            }
        }
        if event == "SessionStart" {
            storage::replace(&cached, additional.as_bytes(), || Ok(()))?;
        }
        context.push_str(&additional);
    }
    Ok(())
}
