use super::*;
use crate::mcp::Event;
#[cfg(unix)]
use scheduler::Backend;

pub struct Host<'a> {
    pub workspace: &'a Path,
    pub mode: &'a str,
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub full_access: bool,
    pub sandbox_read_only: bool,
    pub session_edits: bool,
    pub ask: &'a mut dyn FnMut(Event) -> io::Result<Option<String>>,
    pub emit: &'a mut dyn FnMut(Event),
}

impl Host<'_> {
    fn say(&mut self, text: impl Into<String>) {
        (self.emit)(Event::Notice {
            text: text.into(),
            warning: false,
        });
    }

    fn choose(
        &mut self,
        title: impl Into<String>,
        items: Vec<Vec<String>>,
        selected: &str,
    ) -> io::Result<String> {
        (self.ask)(Event::Choice {
            review: None,
            title: title.into(),
            options: items,
            selected: selected.into(),
            footer: String::new(),
        })
        .map(Option::unwrap_or_default)
    }

    #[cfg(unix)]
    fn need(&mut self, title: &str, items: Vec<Vec<String>>) -> io::Result<String> {
        let answer = self.choose(title, items, "")?;
        if answer.is_empty() {
            Err(cancel())
        } else {
            Ok(answer)
        }
    }

    #[cfg(unix)]
    fn text(&mut self, title: &str) -> io::Result<String> {
        (self.ask)(Event::Text {
            title: title.into(),
            secret: false,
        })?
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .ok_or_else(cancel)
    }
}

#[cfg(unix)]
fn cancel() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

#[cfg(unix)]
fn row(key: &str, text: &str, hint: &str) -> Vec<String> {
    vec![key.into(), text.into(), hint.into()]
}

#[cfg(unix)]
fn access() -> Vec<Vec<String>> {
    vec![
        row(
            "sandboxed",
            "sandboxed (recommended)",
            "workspace writes, filtered environment and configured network policy",
        ),
        row(
            "full-access",
            "full access",
            "host files, network and commands without isolation",
        ),
    ]
}

#[cfg(unix)]
fn clean_name(text: &str) -> io::Result<String> {
    let swapped: String = text
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                ' '
            }
        })
        .collect();
    let name = swapped
        .split_whitespace()
        .map(|part| part.trim_matches(['-', '_']))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if name.is_empty() {
        return Err(error("that name has no letters or digits"));
    }
    Ok(name.chars().take(48).collect())
}

#[cfg(unix)]
fn prompt(text: String) -> io::Result<String> {
    if text.chars().count() > 4000 {
        Err(error("that prompt is too long for a scheduled task"))
    } else {
        Ok(text)
    }
}

#[cfg(unix)]
fn model(host: &mut Host<'_>, title: &str, task: &mut Task, editing: bool) -> io::Result<()> {
    let config = crate::config::Config::load()?;
    let mut choices = Vec::new();
    let saved = config.connection(host.provider).ok();
    let current = host
        .provider
        .or(saved.as_ref().map(|conn| conn.protocol.key()))
        .zip(host.model.or(saved.as_ref().and_then(|conn| conn.model)));
    if editing {
        choices.push(row(
            "keep",
            "keep current setting",
            &description_model(task),
        ));
    }
    if let Some((provider, model)) = current {
        choices.push(row(
            "current",
            &format!("{provider} / {model}"),
            "use this model on every run",
        ));
    }
    choices.extend([
        row(
            "active",
            "whatever is active at run time",
            "follows /connect and /model",
        ),
        row(
            "other",
            "another provider or model…",
            "pick from your saved connections",
        ),
    ]);
    match host.need(title, choices)?.as_str() {
        "keep" => {}
        "active" => {
            task.provider.clear();
            task.model.clear();
        }
        "current" => {
            let (provider, model) = current.ok_or_else(|| error("no active model"))?;
            task.provider = provider.into();
            task.model = model.into();
        }
        _ => {
            let providers = config.providers(None, true);
            let choices = providers
                .iter()
                .filter_map(|provider| {
                    let value = serde_json::to_value(provider).ok()?;
                    let key = value["provider"].as_str()?;
                    if value["supported"] == false {
                        return None;
                    }
                    Some(row(
                        key,
                        value["name"].as_str().unwrap_or(key),
                        value["model"].as_str().unwrap_or(""),
                    ))
                })
                .collect::<Vec<_>>();
            if choices.is_empty() {
                return Err(error(
                    "no saved provider connections; add one with /connect first",
                ));
            }
            let key = host.need("provider for the routine", choices)?;
            let connection = config.connection(Some(&key))?;
            let mut models = vec![row("__type", "type a model name…", "")];
            if let Some(name) = connection.model {
                models.insert(0, row(name, name, "saved"));
            }
            let name = host.need("model for the routine", models)?;
            task.model = if name == "__type" {
                host.text("model name")?
            } else {
                name
            };
            task.provider = key;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn description_model(task: &Task) -> String {
    if task.provider.is_empty() {
        "the active provider and model at run time".into()
    } else {
        format!(
            "{} / {}",
            task.provider,
            if task.model.is_empty() {
                "its saved model"
            } else {
                &task.model
            }
        )
    }
}

pub fn tool_groups(text: &str) -> io::Result<Vec<String>> {
    let lower = text.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "all" | "everything" | "*") {
        return Ok(GROUPS.map(str::to_owned).into());
    }
    let mut groups = vec!["read".to_owned()];
    if matches!(
        lower.as_str(),
        "" | "none" | "read only" | "read-only" | "readonly"
    ) {
        return Ok(groups);
    }
    for value in lower
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | '+'))
        .filter(|item| !item.is_empty())
    {
        let group = match value {
            "shell" | "command" | "exec" => "commands",
            "write" | "edits" | "files" => "edit",
            "internet" | "network" => "web",
            "agent" | "subagents" => "agents",
            other => other,
        };
        if !GROUPS.contains(&group) {
            return Err(error(format!("unknown tool group '{value}'")));
        }
        if !groups.iter().any(|value| value == group) {
            groups.push(group.into());
        }
    }
    Ok(groups)
}

#[cfg(unix)]
fn choose_tools(host: &mut Host<'_>, title: &str, task: &mut Task) -> io::Result<()> {
    let selected = host.need(
        title,
        vec![
            row("read", "read only", "look and report; no changes"),
            row(
                "read,edit",
                "read + edit files",
                "change files, no commands",
            ),
            row(
                "read,edit,commands",
                "edit + run commands",
                "build, test, script",
            ),
            row("read,web", "read + web", "research; no changes"),
            row("all", "everything", "all tool groups"),
            row("custom", "custom…", "pick groups by name"),
        ],
    )?;
    let selected = if selected == "custom" {
        host.text("tools, comma separated")?
    } else {
        selected
    };
    task.tools = tool_groups(&selected)?;
    if task.mcp_servers.is_empty() {
        task.tools.retain(|tool| tool != "mcp");
    }
    Ok(())
}

#[cfg(unix)]
fn details(task: &Task) -> String {
    format!(
        "  does       {}\n  runs       {}\n  folder     {}\n  workspace  {}\n  access     {}\n  tools      {}\n  MCP        {}\n  skills     {}\n  model      {}",
        task.prompt,
        task.schedule.describe(),
        task.cwd.display(),
        if task.workspace == "worktree" {
            "isolated git copy per run"
        } else {
            "directly in the folder"
        },
        task.access,
        task.tools.join(", "),
        names(&task.mcp_servers),
        task.skills
            .as_deref()
            .map_or_else(|| "saved skill settings".into(), names),
        description_model(task)
    )
}

#[cfg(unix)]
fn names(items: &[String]) -> String {
    if items.is_empty() {
        "none".into()
    } else {
        items.join(", ")
    }
}

#[cfg(unix)]
fn parse_names(text: &str) -> Vec<String> {
    match text.to_ascii_lowercase().as_str() {
        "all" | "*" | "every" => vec!["*".into()],
        "none" => Vec::new(),
        _ => text
            .split(|ch: char| ch.is_whitespace() || ch == ',')
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
    }
}

#[cfg(unix)]
fn settings_names(
    host: &mut Host<'_>,
    task: &mut Task,
    settings: &str,
    editing: bool,
) -> io::Result<()> {
    let mut options = vec![
        row("none", "none", ""),
        row("all", "all", ""),
        row("custom", "several…", "type names"),
    ];
    if settings == "skills" {
        options.insert(0, row("saved", "skills enabled in /skills", ""));
    }
    if editing {
        options.insert(0, row("keep", "keep the current setting", ""));
    }
    let selected = host.need(
        if settings == "skills" {
            "skills it may load"
        } else {
            "MCP servers it may use"
        },
        options,
    )?;
    if selected == "keep" {
        return Ok(());
    }
    let chosen = if selected == "custom" {
        parse_names(&host.text(&format!("{settings}, comma separated"))?)
    } else {
        parse_names(&selected)
    };
    if settings == "skills" {
        task.skills = (selected != "saved").then_some(chosen);
    } else {
        task.mcp_servers = chosen;
        task.tools.retain(|group| group != "mcp");
        if !task.mcp_servers.is_empty() {
            task.tools.push("mcp".into());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn schedule(host: &mut Host<'_>, args: &str) -> io::Result<()> {
    let backend = Backend::detect();
    backend.available()?;
    let mut count = 0;
    let mut step = |title| {
        count += 1;
        format!("step {count} · {title}")
    };
    let text = prompt(if args.is_empty() {
        host.text(&step("what should the routine do?"))?
    } else {
        args.into()
    })?;
    let name = clean_name(&host.text(&step("short name for the routine"))?)?;
    let location = host.need(
        &step("work directory"),
        vec![
            row("here", "this project", &host.workspace.to_string_lossy()),
            row("other", "another folder…", "type a path"),
        ],
    )?;
    let cwd = if location == "other" {
        let path = crate::sessions::expand_home(
            host.text(&step("folder to work in (absolute or ~ path)"))?
                .into(),
        )?;
        crate::sessions::resolve_workspace(host.workspace.join(path))?
    } else {
        host.workspace.to_owned()
    };
    let workspace = if repository(&cwd).is_some() {
        host.need(
            &step("how should it work there?"),
            vec![
                row(
                    "worktree",
                    "isolated git copy",
                    "fresh checkout each run; edits kept aside for review",
                ),
                row(
                    "project",
                    "directly in the folder",
                    "changes land in your working tree",
                ),
            ],
        )?
    } else {
        "project".into()
    };
    let mut task = Task {
        id: uuid::Uuid::new_v4().simple().to_string()[..12].into(),
        name,
        prompt: text,
        cwd,
        workspace,
        created: now(),
        ..Task::default()
    };
    model(host, &step("which model should it use?"), &mut task, false)?;
    task.access = host.need(&step("access level"), access())?;
    choose_tools(host, &step("allowed tools"), &mut task)?;
    if !extensions::servers(Some(&task.cwd))?.is_empty() {
        settings_names(host, &mut task, "mcp", false)?;
    } else {
        host.say("no MCP servers are enabled; turn one on in /mcp to use it in a routine");
    }
    if home()?
        .join("skills")
        .read_dir()
        .is_ok_and(|mut entries| entries.next().is_some())
    {
        settings_names(host, &mut task, "skills", false)?;
    }
    let frequency = host.need(
        &step("how often?"),
        vec![
            row("every 30m", "every 30m", "twice an hour"),
            row("hourly", "hourly", "on the hour"),
            row("daily at 09:00", "daily at 09:00", "every morning"),
            row("mon at 18:30", "mon at 18:30", "once a week"),
            row("at startup", "at startup", "when you log in"),
            row("custom", "custom…", ""),
        ],
    )?;
    task.schedule = Schedule::parse(&if frequency == "custom" {
        host.text(&step("schedule, e.g. 'every 45m' or 'daily at 07:15'"))?
    } else {
        frequency
    })?;
    host.say(format!(
        "⚑ new routine: {}\n{}{}",
        task.name,
        details(&task),
        if task.access == "full-access" {
            "\n  full access runs unattended on your host without isolation"
        } else {
            ""
        }
    ));
    if host.choose(
        format!("create '{}'?", task.name),
        vec![
            row("yes", "yes, install it", backend.name()),
            row("no", "no", ""),
        ],
        "",
    )? != "yes"
    {
        return Err(cancel());
    }
    let _lock = edit_lock()?;
    let mut tasks = tasks()?;
    let timing = task.schedule.describe();
    tasks.push(task);
    save(&tasks)?;
    let note = match backend.install(tasks.last().unwrap()) {
        Ok(note) => note,
        Err(error) => {
            tasks.pop();
            save(&tasks).map_err(|rollback| {
                super::error(format!(
                    "{error}; task registry rollback failed: {rollback}"
                ))
            })?;
            return Err(error);
        }
    };
    host.say(format!(
        "✓ {note} - runs {timing}; review it with /routines"
    ));
    Ok(())
}

#[cfg(unix)]
fn when(row: &Value) -> String {
    row["ts"]
        .as_f64()
        .and_then(|ts| Duration::try_from_secs_f64(ts).ok())
        .and_then(|time| UNIX_EPOCH.checked_add(time))
        .and_then(|time| crate::local_time::minute(time).ok())
        .unwrap_or_else(|| "unknown time".into())
}

#[cfg(unix)]
fn run_line(row: &Value) -> String {
    if row["event"] == "skipped" {
        return format!("skipped ({})", row["reason"].as_str().unwrap_or("not run"));
    }
    let status = if row["ok"] == true {
        "ok"
    } else {
        row["status"].as_str().unwrap_or("failed")
    };
    format!(
        "{status} in {:.0}s",
        row["seconds"].as_f64().unwrap_or_default()
    )
}

#[cfg(unix)]
fn recent(task: &Task) -> Vec<Value> {
    history(task)
        .into_iter()
        .rev()
        .filter(|row| matches!(row["event"].as_str(), Some("finished" | "skipped")))
        .take(20)
        .collect()
}

#[cfg(unix)]
fn show_output(host: &mut Host<'_>, task: &Task, run: Option<&Value>) -> io::Result<()> {
    let Some(run) = run else {
        host.say(format!("{} has not run yet", task.name));
        return Ok(());
    };
    let output = run["run"]
        .as_str()
        .filter(|id| name_is_safe(id))
        .and_then(|id| fs::read(outputs(task).ok()?.join(format!("{id}.json"))).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    let mut body = format!(
        "⚑ {} · {}\n  result     {}",
        task.name,
        when(run),
        run_line(run)
    );
    for (label, value) in [
        ("attempts", &run["attempts"]),
        ("session", &run["session"]),
        ("changes", &run["worktree"]),
    ] {
        if let Some(value) = value.as_str().filter(|value| !value.is_empty()) {
            body.push_str(&format!("\n  {label:<11}{value}"));
        } else if let Some(value) = value.as_u64() {
            body.push_str(&format!("\n  {label:<11}{value}"));
        }
    }
    if !output["model"].is_null() {
        body.push_str(&format!(
            "\n  model      {} / {}\n  tokens     {} in · {} out",
            output["provider"].as_str().unwrap_or(""),
            output["model"].as_str().unwrap_or(""),
            output["input_tokens"].as_u64().unwrap_or(0),
            output["output_tokens"].as_u64().unwrap_or(0)
        ));
    }
    for problem in output["errors"]
        .as_array()
        .or_else(|| run["errors"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        body.push_str(&format!("\n  ! {problem}"));
    }
    if let Some(text) = output["output"].as_str().filter(|text| !text.is_empty()) {
        body.push_str(&format!("\n\n{text}"));
    }
    host.say(body);
    Ok(())
}

#[cfg(unix)]
fn update_task(
    id: &str,
    edit: impl FnOnce(&mut Vec<Task>, usize) -> io::Result<()>,
) -> io::Result<()> {
    let _lock = edit_lock()?;
    let mut tasks = tasks()?;
    let index = tasks
        .iter()
        .position(|task| task.id == id)
        .ok_or_else(|| error("routine was removed"))?;
    edit(&mut tasks, index)
}

#[cfg(unix)]
fn edit_task(host: &mut Host<'_>, mut task: Task) -> io::Result<()> {
    loop {
        let field = host.choose(
            format!("edit {}", task.name),
            vec![
                row("prompt", "what it does", &task.prompt),
                row("model", "model", &description_model(&task)),
                row("access", "access level", &task.access),
                row("tools", "allowed tools", &task.tools.join(", ")),
                row("mcp", "MCP servers", &names(&task.mcp_servers)),
                row("skills", "skills", ""),
                row("", "done", ""),
            ],
            "",
        )?;
        let changed = (|| {
            match field.as_str() {
                "prompt" => task.prompt = prompt(host.text("what should the routine do?")?)?,
                "model" => model(host, "which model should it use?", &mut task, true)?,
                "access" => {
                    let wanted = host.need("access level", access())?;
                    if wanted == "full-access"
                        && task.access != wanted
                        && host.choose(
                            "full access runs unattended on your host without isolation",
                            vec![
                                row("no", "keep it sandboxed", ""),
                                row("full-access", "yes, full access", ""),
                            ],
                            "",
                        )? != "full-access"
                    {
                        return Err(cancel());
                    }
                    task.access = wanted;
                }
                "tools" => choose_tools(host, "allowed tools", &mut task)?,
                "mcp" | "skills" => settings_names(host, &mut task, &field, true)?,
                _ => return Ok(false),
            }
            Ok(true)
        })();
        match changed {
            Ok(false) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
            Ok(true) => {}
        }
        update_task(&task.id, |tasks, index| {
            let saved = &mut tasks[index];
            match field.as_str() {
                "prompt" => saved.prompt.clone_from(&task.prompt),
                "model" => {
                    saved.model.clone_from(&task.model);
                    saved.provider.clone_from(&task.provider);
                }
                "access" => saved.access.clone_from(&task.access),
                "tools" => saved.tools.clone_from(&task.tools),
                "mcp" => {
                    saved.mcp_servers.clone_from(&task.mcp_servers);
                    saved.tools.clone_from(&task.tools);
                }
                "skills" => saved.skills.clone_from(&task.skills),
                _ => {}
            }
            save(tasks)
        })?;
        host.say(format!(
            "✓ {}: {field} updated; applies from the next run",
            task.name
        ));
    }
}

#[cfg(unix)]
fn routines(host: &mut Host<'_>) -> io::Result<()> {
    let tasks = tasks()?;
    if tasks.is_empty() {
        host.say("no routines yet - make one with /schedule");
        return Ok(());
    }
    let backend = Backend::detect();
    let mut summary = format!(
        "⚑ {} routine{}",
        tasks.len(),
        if tasks.len() == 1 { "" } else { "s" }
    );
    let mut options = Vec::new();
    for task in &tasks {
        let last = recent(task).first().map_or_else(
            || "never".into(),
            |row| format!("{} · {}", when(row), run_line(row)),
        );
        summary.push_str(&format!(
            "\n  {}  {}{}\n    {} · {}\n    {} · {}\n    {}\n    {}\n    last run: {last}",
            task.name,
            task.id,
            if task.enabled { "" } else { " disabled" },
            task.schedule.describe(),
            backend.status(task),
            task.access,
            task.tools.join(", "),
            task.cwd.display(),
            task.prompt.chars().take(100).collect::<String>()
        ));
        if !task.cwd.is_dir() {
            summary.push_str("\n    ! its folder is gone; runs will fail until it is back");
        }
        options.push(row(&task.id, &task.name, &last));
    }
    host.say(summary);
    options.push(row("", "done", ""));
    let selected = host.choose("open a routine", options, "")?;
    let Some(task) = tasks.into_iter().find(|task| task.id == selected) else {
        return Ok(());
    };
    let runs = recent(&task);
    let copies = kept(&task)?;
    let mut options = vec![
        row("latest", "latest output", ""),
        row(
            "history",
            "run history",
            &format!("{} recorded", runs.len()),
        ),
        row("details", "settings", &task.access),
        row(
            "edit",
            "edit",
            "prompt, model, access, tools, MCP servers, skills",
        ),
        row(
            "run",
            "run now",
            if task.enabled {
                "starts an unattended run now"
            } else {
                "enable it first"
            },
        ),
        row(
            "repair",
            "update scheduler registration",
            "switch an existing routine to the current runner",
        ),
        row(
            "toggle",
            if task.enabled { "disable" } else { "enable" },
            &task.schedule.describe(),
        ),
    ];
    if !copies.is_empty() {
        options.push(row("copies", "kept git copies", "review or discard"));
    }
    options.extend([
        row(
            "remove",
            "remove",
            "uninstall and forget its history and copies",
        ),
        row("", "done", ""),
    ]);
    match host.choose(&task.name, options, "")?.as_str() {
        "latest" => show_output(host, &task, runs.first())?,
        "history" if runs.is_empty() => host.say(format!("{} has not run yet", task.name)),
        "history" => {
            let mut options = runs.iter().enumerate().map(|(index, run)| row(&index.to_string(), &when(run), &run_line(run))).collect::<Vec<_>>();
            options.push(row("", "done", ""));
            if let Ok(index) = host.choose(format!("{} · recent runs", task.name), options, "")?.parse::<usize>() {
                show_output(host, &task, runs.get(index))?;
            }
        }
        "details" => host.say(format!("⚑ {} settings\n  id         {}\n{}\n  timeout    {}s per attempt\n  retries    {} (wait {}s)\n  overlap    {}\n  timezone   {}",
            task.name, task.id, details(&task), task.timeout, task.retries, task.retry_delay,
            if task.allow_overlap { "allowed" } else { "skipped while running" }, task.timezone)),
        "edit" => edit_task(host, task)?,
        "run" => update_task(&task.id, |tasks, index| {
            if !tasks[index].enabled { return Err(error("enable the routine before running it")); }
            runner::start(&tasks[index])?;
            host.say("✓ started; its output appears here in /routines when done");
            Ok(())
        })?,
        "repair" => {
            if host.choose("update the scheduler registration?", vec![
                row("yes", "install the current runner", backend.name()), row("no", "cancel", ""),
            ], "no")? == "yes" {
                update_task(&task.id, |tasks, index| {
                    host.say(backend.install(&tasks[index])?);
                    Ok(())
                })?;
            }
        }
        "toggle" => update_task(&task.id, |tasks, index| {
            let wanted = !tasks[index].enabled;
            backend.enable(&tasks[index], wanted)?;
            tasks[index].enabled = wanted;
            if let Err(error) = save(tasks) {
                let _ = backend.enable(&tasks[index], !wanted);
                return Err(error);
            }
            host.say(format!("✓ {} {}", tasks[index].name, if wanted { "enabled" } else { "disabled" }));
            Ok(())
        })?,
        "copies" => {
            host.say(format!("{}\n  bring commits back with: git fetch PATH eirene/RUN_ID",
                copies.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join("\n")));
            if host.choose("discard kept copies?", vec![row("keep", "keep them", "review first"),
                row("discard", "discard all", "deletes the copies and any changes in them")], "")? == "discard" {
                let _lock = edit_lock()?;
                let _activity = activity(&task, false)?;
                let available = kept(&task)?;
                for path in copies.iter().filter(|path| available.contains(path)) { fs::remove_dir_all(path)?; }
                host.say("✓ discarded kept copies");
            }
        }
        "remove" => {
            if host.choose("remove this routine and its saved runs and copies?", vec![
                row("no", "keep it", ""), row("yes", "remove it", ""),
            ], "no")? != "yes" { return Ok(()); }
            update_task(&task.id, |tasks, index| {
            let _activity = activity(&tasks[index], false)?;
            if run_lock_path(&tasks[index])?.exists() { return Err(error("wait for the active routine before removing it")); }
            let task = tasks.remove(index);
            save(tasks)?;
            match backend.remove(&task) {
                Ok(note) => {
                    remove_file(&history_path(&task)?)?;
                    for folder in [outputs(&task)?, super::copies(&task)?] {
                        if folder.exists() { fs::remove_dir_all(folder)?; }
                    }
                    host.say(format!("✓ {note}"));
                    Ok(())
                }
                Err(error) => { tasks.insert(index, task); let _ = save(tasks); Err(error) }
            }
            })?;
        }
        _ => {}
    }
    Ok(())
}

pub fn command_args(input: &str) -> Option<(&'static str, &str)> {
    let (command, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    [
        #[cfg(unix)]
        "schedule",
        #[cfg(unix)]
        "routines",
        "sandbox",
        "permissions",
        "doctor",
    ]
    .into_iter()
    .find(|name| {
        command
            .strip_prefix('/')
            .is_some_and(|command| command.eq_ignore_ascii_case(name))
    })
    .map(|name| (name, args.trim()))
}

pub fn dispatch(host: &mut Host<'_>, name: &str, args: &str) -> io::Result<()> {
    match name {
        #[cfg(unix)]
        "schedule" => match schedule(host, args) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                host.say("cancelled");
                Ok(())
            }
            result => result,
        },
        #[cfg(unix)]
        "routines" => routines(host),
        "doctor" => {
            let (text, _) = crate::diagnostics::slash(host.workspace, args)?;
            (host.emit)(Event::Popup {
                title: "Doctor".into(),
                text,
                detail: None,
            });
            Ok(())
        }
        "sandbox" => {
            if !args.is_empty() {
                return Err(error(
                    "/sandbox shows status; platform isolation is automatic and has no container or image options",
                ));
            }
            let config = crate::config::Config::load()?;
            let network_enabled = host.full_access || !config.isolate_network();
            let (runtime, status, notes) = if host.full_access {
                ("Host (no isolation)", "Full access", "Host access; approvals follow the mode. OS privileges still apply.\nPlan mode remains read-only.".into())
            } else {
                native_tools::sandbox_status(
                    host.workspace,
                    !host.sandbox_read_only && host.mode != "plan",
                    network_enabled,
                )
            };
            let edits = match host.mode {
                _ if host.sandbox_read_only => "Blocked",
                "plan" => "Blocked",
                "auto" => "Automatic",
                _ if host.session_edits => "Allowed for this session",
                _ => "Approval required",
            };
            let external = if host.full_access {
                "Allowed"
            } else {
                if config.strict() {
                    "Restricted"
                } else if cfg!(unix) {
                    "Broad reads except protected paths · external writes need approval"
                } else {
                    "AppContainer snapshot"
                }
            };
            let network = if !host.full_access && network_enabled {
                "Enabled in configuration"
            } else if host.full_access {
                "Enabled"
            } else {
                "Disabled for shell commands"
            };
            let permission = if host.full_access {
                "danger-full-access"
            } else if host.sandbox_read_only {
                "read-only"
            } else {
                "workspace-write"
            };
            let profile = if host.full_access {
                "Full access"
            } else if config.strict() {
                "Strict"
            } else {
                "Developer"
            };
            let temporary = match (host.full_access, config.strict(), host.sandbox_read_only) {
                (true, _, _) => "Host",
                (_, true, _) => "Restricted",
                (_, _, true) => "No writable session cache",
                _ if cfg!(windows) => "Disposable AppContainer storage",
                _ => "Persistent session storage and managed caches",
            };
            let notes = format!(
                "Temporary       {temporary}\nProfile         {profile}\nTrusted MCP     Native, independent of shell access\n{notes}"
            );
            let notes_lines = notes.lines().map(str::to_owned).collect::<Vec<_>>();
            (host.emit)(Event::Popup {
                title: "Sandbox".into(),
                text: format!(
                    "Permissions     {permission}\nRuntime         {runtime}\nStatus          {status}\nWorkspace       {}\nMode            {}\nEdits           {edits}\nExternal paths  {external}\nNetwork         {network}\n\n{notes}\nUse /permissions to change access for this process.",
                    host.workspace.display(),
                    host.mode
                ),
                detail: Some(json!({
                    "kind": "sandbox",
                    "profile": profile,
                    "temporary": temporary,
                    "permission": permission,
                    "runtime": runtime,
                    "status": status,
                    "workspace": host.workspace.display().to_string(),
                    "mode": host.mode,
                    "edits": edits,
                    "external": external,
                    "network": network,
                    "notes": notes_lines,
                })),
            });
            Ok(())
        }
        "permissions" => {
            let current = if host.full_access {
                "danger-full-access"
            } else if host.sandbox_read_only {
                "read-only"
            } else {
                "workspace-write"
            };
            let wanted = if args.is_empty() {
                host.choose(
                    "Permissions",
                    [
                        ("read-only", "Read only", "Shell cannot write files."),
                        (
                            "workspace-write",
                            "Workspace write",
                            "Shell can write inside the workspace and temporary directories.",
                        ),
                        (
                            "danger-full-access",
                            "Full access",
                            "Shell runs with host access. Approvals follow the active mode.",
                        ),
                    ]
                    .into_iter()
                    .map(|(key, title, notes)| {
                        vec![
                            key.into(),
                            title.into(),
                            if current == key {
                                "current".into()
                            } else {
                                String::new()
                            },
                            notes.into(),
                        ]
                    })
                    .collect(),
                    current,
                )?
            } else {
                args.to_ascii_lowercase()
            };
            let wanted = match wanted.as_str() {
                "" => return Ok(()),
                "sandboxed" | "workspace-write" => "workspace-write",
                "full-access" | "danger-full-access" => "danger-full-access",
                "read-only" => "read-only",
                _ => {
                    return Err(error(
                        "use /permissions read-only, workspace-write, or danger-full-access",
                    ));
                }
            };
            if (host.full_access && wanted != "danger-full-access")
                || (!host.sandbox_read_only && wanted == "read-only")
            {
                crate::process_menu::stop_all()?;
            }
            (host.emit)(Event::Data {
                data: json!({
                    "full_access": wanted == "danger-full-access",
                    "sandbox_read_only": wanted == "read-only",
                }),
            });
            host.say(format!("Permissions: {wanted}."));
            Ok(())
        }
        _ => Err(error("unknown routine command")),
    }
}

pub fn headless(
    host: Host<'_>,
    name: &str,
    args: &str,
    choices: &[String],
    inputs: &[String],
) -> (String, Value, io::Result<()>) {
    let mut choices = choices.iter();
    let mut inputs = inputs.iter();
    let text = std::cell::RefCell::new(String::new());
    let data = std::cell::RefCell::new(Value::Null);
    let mut ask = |event| match event {
        Event::Choice { title, options, .. } => {
            if let Some(key) = choices.next() {
                if options.iter().any(|row| row[0] == *key) {
                    return Ok(Some(key.clone()));
                }
                return Err(error(format!("invalid --choice {key:?} for {title}")));
            }
            text.borrow_mut().push_str(&format!("{title}\n"));
            *data.borrow_mut() = json!(
                options
                    .iter()
                    .map(|row| {
                        text.borrow_mut().push_str(&format!(
                            "  {}\n",
                            row.iter()
                                .filter(|value| !value.is_empty())
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(" — ")
                        ));
                        json!({"key": row[0], "label": row[1], "details": row[2..]})
                    })
                    .collect::<Vec<_>>()
            );
            if name == "schedule"
                || options
                    .iter()
                    .any(|row| row[0] == "discard" || row[0] == "yes")
            {
                return Err(error(
                    "an explicit --choice KEY is required for this action",
                ));
            }
            Ok(None)
        }
        Event::Text { title, .. } => inputs
            .next()
            .cloned()
            .map(Some)
            .ok_or_else(|| error(format!("{title}: supply --command-input TEXT"))),
        _ => Ok(None),
    };
    let mut emit = |event| match event {
        Event::Notice { text: line, .. } | Event::Popup { text: line, .. } => {
            text.borrow_mut().push_str(&line);
            text.borrow_mut().push('\n');
        }
        Event::Data { data: value } => *data.borrow_mut() = value,
        _ => {}
    };
    let result = dispatch(
        &mut Host {
            workspace: host.workspace,
            mode: host.mode,
            provider: host.provider,
            model: host.model,
            full_access: host.full_access,
            sandbox_read_only: host.sandbox_read_only,
            session_edits: host.session_edits,
            ask: &mut ask,
            emit: &mut emit,
        },
        name,
        args,
    )
    .and_then(|()| {
        if choices.next().is_some() || inputs.next().is_some() {
            Err(error("unused --choice or --command-input arguments"))
        } else {
            Ok(())
        }
    });
    (text.into_inner(), data.into_inner(), result)
}
