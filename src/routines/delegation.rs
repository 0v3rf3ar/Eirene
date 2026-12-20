use super::*;
use crate::storage;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Clone, Deserialize, Serialize)]
struct Link {
    id: String,
    parent: String,
    root: String,
    workspace: PathBuf,
    name: String,
}

fn links(workspace: &Path) -> io::Result<Vec<Link>> {
    let path = home()?.join("subagents");
    let entries = match fs::read_dir(path) {
        Ok(rows) => rows,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    Ok(entries
        .filter_map(Result::ok)
        .filter_map(|entry| fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<Link>(&bytes).ok())
        .filter(|link| link.workspace == workspace)
        .collect())
}

pub fn session_tree(workspace: &Path, id: &str, action: &str) -> io::Result<Vec<(String, String)>> {
    let rows = links(workspace)?;
    let current = rows.iter().find(|row| row.id == id);
    let root = current.map_or(id, |row| row.root.as_str());
    match action {
        "parent" => Ok(current
            .map(|row| vec![("Parent session".into(), row.parent.clone())])
            .unwrap_or_default()),
        "root" => Ok(vec![("Root session".into(), root.into())]),
        "" => {
            let mut result = rows
                .iter()
                .filter(|row| row.root == root)
                .map(|row| (row.name.clone(), row.id.clone()))
                .collect::<Vec<_>>();
            result.sort();
            if root != id {
                result.insert(0, ("Root session".into(), root.into()));
            }
            Ok(result)
        }
        target if target == root || rows.iter().any(|row| row.root == root && row.id == target) => {
            Ok(vec![("Subagent session".into(), target.into())])
        }
        _ => Err(error(
            "use /subagents [parent | root | SESSION_ID] in this session's tree",
        )),
    }
}

pub fn profiles() -> io::Result<Vec<String>> {
    let config = crate::config::Config::load()?;
    let mut rows = Vec::new();
    for (name, bundle) in crate::mcp::plugins()? {
        if !crate::mcp::trusted(&config, &name) {
            continue;
        }
        for path in crate::mcp::markdown(&bundle, "agents") {
            if let Some(agent) = path.file_stem().and_then(|stem| stem.to_str()) {
                rows.push(format!("{name}:{agent}"));
            }
        }
    }
    Ok(rows)
}

pub(super) fn spec() -> Value {
    json!({"name":"delegate_tasks","description":"Delegate independent workspace inspection only. No shell, network, downloads, extraction or file changes. Perform operational tasks yourself.",
        "parameters":{"type":"object","properties":{"tasks":{"type":"array","maxItems":4,"items":{"type":"object","properties":{
            "name":{"type":"string"},"prompt":{"type":"string"},"agent":{"type":"string","description":"Optional trusted plugin:name profile. Omit for a general workspace inspection."},"read_only":{"type":"boolean"}
        },"required":["name","prompt"]}}},"required":["tasks"]}})
}

pub(super) fn call(
    workspace: &Path,
    parent: &str,
    task: &Task,
    args: &Value,
    deadline: Instant,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    let jobs = args["tasks"]
        .as_array()
        .filter(|rows| (1..=4).contains(&rows.len()))
        .ok_or_else(|| error("choose one to four specialist tasks"))?;
    let mut jobs_ready = Vec::new();
    let settings = crate::config::Config::load()?;
    let plugins = crate::mcp::plugins()?;
    for job in jobs {
        let name = job["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty() && name.len() <= 80)
            .ok_or_else(|| error("each agent needs a short name"))?;
        let prompt = job["prompt"]
            .as_str()
            .filter(|prompt| !prompt.trim().is_empty() && prompt.len() <= 20_000)
            .ok_or_else(|| error("each agent needs a prompt"))?;
        if job["read_only"] == false {
            return Err(error("delegated runs are read-only"));
        }
        if jobs_ready.iter().any(|(key, _, _)| *key == name) {
            return Err(error("agent names must be unique within a batch"));
        }
        let profile = if let Some(profile) = job["agent"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != "general")
        {
            let (plugin, agent) = profile
                .split_once(':')
                .ok_or_else(|| error("agent profile requires plugin:name"))?;
            let bundle = plugins
                .get(plugin)
                .filter(|_| crate::mcp::trusted(&settings, plugin))
                .ok_or_else(|| error("agent plugin is unavailable"))?;
            let file = crate::mcp::markdown(bundle, "agents")
                .into_iter()
                .find(|path| path.file_stem().is_some_and(|stem| stem == agent))
                .ok_or_else(|| error("specialist profile does not exist"))?;
            if file.metadata()?.len() > 65_536 {
                return Err(error("specialist profile is too large"));
            }
            fs::read_to_string(file)?
        } else {
            String::new()
        };
        jobs_ready.push((name, prompt, profile));
    }
    let dir = home()?.join("subagents");
    fs::create_dir_all(&dir)?;
    let sessions = home()?.join("sessions");
    let root = links(workspace)?
        .into_iter()
        .find(|row| row.id == parent)
        .map_or_else(|| parent.to_owned(), |row| row.root);
    let child_task = Task {
        cwd: workspace.into(),
        tools: vec!["read".into()],
        access: "sandboxed".into(),
        ..task.clone()
    };
    let count = jobs_ready.len();
    let workers = (0..count)
        .map(|_| crate::cancellation::Cancellation::default())
        .collect::<Vec<_>>();
    std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::channel();
        for (index, (name, prompt, profile)) in jobs_ready.into_iter().enumerate() {
            let send = send.clone();
            let child_task = &child_task;
            let dir = &dir;
            let sessions = &sessions;
            let root = &root;
            let cancel = &workers[index];
            scope.spawn(move || {
                let result = (|| -> io::Result<String> {
                    let id = uuid::Uuid::new_v4().to_string();
                    let link = Link {
                        id: id.clone(),
                        parent: parent.into(),
                        root: root.clone(),
                        workspace: workspace.into(),
                        name: name.into(),
                    };
                    save_link(dir, &link)?;
                    let output = run_agent(
                        &link, sessions, child_task, prompt, &profile, deadline, cancel,
                    )?;
                    Ok(format!(
                        "## {name} · session {id}\n{}",
                        output.chars().take(12_000).collect::<String>()
                    ))
                })();
                let _ = send.send((
                    index,
                    result.unwrap_or_else(|err| format!("## {name}\nAgent stopped: {err}")),
                ));
            });
        }
        drop(send);
        let mut reports = vec![String::new(); count];
        for _ in 0..count {
            loop {
                let stopped = cancel
                    .map_or(Ok(()), crate::cancellation::Cancellation::check)
                    .and_then(|()| {
                        if Instant::now() >= deadline {
                            Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "delegation deadline reached",
                            ))
                        } else {
                            Ok(())
                        }
                    });
                if let Err(err) = stopped {
                    for worker in &workers {
                        worker.cancel();
                    }
                    return Err(err);
                }
                match receive.recv_timeout(Duration::from_millis(100)) {
                    Ok((index, result)) => {
                        reports[index] = result;
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(error("specialist worker disconnected"));
                    }
                }
            }
        }
        Ok(reports.join("\n\n"))
    })
}

fn save_link(dir: &Path, link: &Link) -> io::Result<()> {
    storage::replace(
        &dir.join(format!("{}.json", link.id)),
        &serde_json::to_vec(link)?,
        || Ok(()),
    )
}

fn run_agent(
    link: &Link,
    sessions: &Path,
    task: &Task,
    prompt: &str,
    profile: &str,
    deadline: Instant,
    cancel: &crate::cancellation::Cancellation,
) -> io::Result<String> {
    cancel.check()?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(error("delegation deadline reached"));
    }
    let workspace = if task.cwd.is_dir() {
        &task.cwd
    } else {
        &link.workspace
    };
    let writable = workspace != &link.workspace;
    let exists = sessions.join(format!("{}.jsonl", link.id)).is_file();
    let mut turn = crate::turn::Turn::prepare(crate::turn::Request {
        directory: sessions,
        resume: exists.then_some(&link.id),
        pending_id: (!exists).then_some(&link.id),
        workspace: Some(workspace),
        provider: Some(&task.provider),
        model: Some(task.model.clone()),
        timeout: Some(remaining.as_secs().clamp(1, 300) as u32),
        max_tokens: writable.then_some(48_000),
    })?;
    if !exists {
        turn.set_session_name(&link.name)?;
    }
    let tools = native_tools::Tools::with_deadline(task, workspace, deadline, false);
    let mut output = String::new();
    turn.execute_bounded(
        prompt,
        &tools.specs(),
        &|name, args| {
            if writable && matches!(name, "write_file" | "edit_file") && args["path"].as_str().is_some_and(|path| {
                crate::workspace_path::resolve(workspace, path, true).is_ok_and(|path|
                    path.components().any(|component| component.as_os_str() == ".git"))
            }) {
                return Ok(crate::providers::ToolResult { output: "Git metadata is protected".into(), error: true, image: None });
            }
            Ok(tools.call_cancellable(name, args, Some(cancel), None))
        },
        &if writable {
            "\nWork in this isolated checkout. Report your changes and verification needed by the parent agent.".into()
        } else {
            format!("\nRead-only specialist profile:\n{profile}")
        },
        &mut output,
        Some(cancel),
    )?;
    Ok(output.chars().take(12_000).collect())
}

use crate::cancellation::Cancellation;
use std::sync::{Arc, Mutex};

struct LiveAgent {
    link: Link,
    sessions: PathBuf,
    task: Task,
    worktree: Option<PathBuf>,
    state: Mutex<LiveState>,
}

#[derive(Default)]
struct LiveState {
    cancel: Option<Arc<Cancellation>>,
    report: Option<(bool, String)>,
    follow_up: Option<(String, Instant)>,
}

static AGENTS: Mutex<BTreeMap<String, Arc<LiveAgent>>> = Mutex::new(BTreeMap::new());

impl LiveAgent {
    fn start(self: &Arc<Self>, prompt: String, deadline: Instant) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        if Instant::now() >= deadline {
            return Err(error("delegation deadline reached"));
        }
        if let Some(cancel) = &state.cancel {
            cancel.check()?;
            if state.follow_up.is_some() {
                return Err(error("the agent already has a queued follow-up"));
            }
            state.follow_up = Some((prompt, deadline));
            return Ok(());
        }
        let cancel = Arc::new(Cancellation::default());
        let worker = Arc::clone(self);
        let worker_cancel = Arc::clone(&cancel);
        std::thread::Builder::new().spawn(move || {
            let mut turn = (prompt, deadline);
            loop {
                let report = run_agent(
                    &worker.link,
                    &worker.sessions,
                    &worker.task,
                    &turn.0,
                    "",
                    turn.1,
                    &worker_cancel,
                );
                let mut state = worker.state.lock().unwrap();
                state.report = Some(match report {
                    Ok(output) => (true, output),
                    Err(err) => (false, err.to_string()),
                });
                if let Some(follow_up) = state
                    .follow_up
                    .take()
                    .filter(|_| worker_cancel.check().is_ok())
                {
                    turn = follow_up;
                } else {
                    state.cancel = None;
                    break;
                }
            }
        })?;
        state.report = None;
        state.cancel = Some(cancel);
        Ok(())
    }

    fn status(&self) -> Value {
        let state = self.state.lock().unwrap();
        let (status, report) = match (&state.cancel, &state.report) {
            (None, Some((true, report))) => ("completed", Some(report)),
            (None, Some((false, report))) => ("stopped", Some(report)),
            _ => ("running", state.report.as_ref().map(|(_, report)| report)),
        };
        json!({"agent_id": self.link.id, "name": self.link.name, "status": status, "report": report, "follow_up_queued": state.follow_up.is_some(), "worktree": self.worktree})
    }
}

pub(super) fn live_spec() -> Value {
    json!({"name":"manage_agent","description":"Manage a background workspace specialist without shell or network access. Start with write_workspace to allow edits in a detached Git worktree based on HEAD. After it finishes, use diff to review its patch, then apply and verify selected changes in the parent workspace. Close removes a clean worktree. Send queues a follow-up in the same agent session.",
        "parameters":{"type":"object","properties":{
            "action":{"type":"string","enum":["start","list","status","wait","send","interrupt","diff","close"]},
            "agent_id":{"type":"string"},"name":{"type":"string"},"prompt":{"type":"string"},
            "wait_seconds":{"type":"integer","minimum":0,"maximum":30},"write_workspace":{"type":"boolean"},"timeout_seconds":{"type":"integer","minimum":1,"maximum":300}
        },"required":["action"]}})
}

pub(super) fn live_call(
    workspace: &Path,
    parent: &str,
    task: &Task,
    args: &Value,
    deadline: Instant,
    cancel: Option<&Cancellation>,
) -> io::Result<String> {
    if !task.tools.iter().any(|tool| tool == "agents") {
        return Err(error("tool is disabled"));
    }
    let field = |key: &str, max: usize| {
        args[key]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= max)
            .ok_or_else(|| error(format!("expected {key} (up to {max} bytes)")))
    };
    let action = field("action", 16)?;
    let budget = deadline.min(
        Instant::now()
            + Duration::from_secs(
                args["timeout_seconds"]
                    .as_u64()
                    .unwrap_or(180)
                    .clamp(1, 300),
            ),
    );
    let owned =
        |agent: &LiveAgent| agent.link.workspace == workspace && agent.link.parent == parent;
    let mut agents = AGENTS.lock().unwrap();
    if action == "list" {
        return Ok(json!(
            agents
                .values()
                .filter(|agent| owned(agent))
                .map(|agent| agent.status())
                .collect::<Vec<_>>()
        )
        .to_string());
    }
    if action == "start" {
        let name = field("name", 80)?;
        let prompt = field("prompt", 20_000)?;
        if agents
            .values()
            .filter(|agent| owned(agent) && agent.state.lock().unwrap().cancel.is_some())
            .count()
            >= 4
        {
            return Err(error("four agents are already running in this session"));
        }
        if agents.len() >= 64 {
            let completed = agents
                .iter()
                .find(|(_, agent)| {
                    agent.worktree.is_none() && agent.state.lock().unwrap().cancel.is_none()
                })
                .map(|(id, _)| id.clone())
                .ok_or_else(|| error("background agent limit reached"))?;
            agents.remove(&completed);
        }
        let root = links(workspace)?
            .into_iter()
            .find(|row| row.id == parent)
            .map_or_else(|| parent.to_owned(), |row| row.root);
        let id = uuid::Uuid::new_v4().to_string();
        let link = Link {
            id: id.clone(),
            parent: parent.into(),
            root,
            workspace: workspace.into(),
            name: name.into(),
        };
        let dir = home()?.join("subagents");
        fs::create_dir_all(&dir)?;
        save_link(&dir, &link)?;
        let sessions = home()?.join("sessions");
        let worktree = if args["write_workspace"] == true {
            if !task.tools.iter().any(|group| group == "edit") {
                return Err(error("write-capable agents require the edit tool group"));
            }
            if agents
                .values()
                .filter(|agent| owned(agent) && agent.worktree.is_some())
                .count()
                >= 4
            {
                return Err(error(
                    "close a worktree before starting another write-capable agent",
                ));
            }
            let directory = home()?.join("agent-worktrees");
            fs::create_dir_all(&directory)?;
            let path = directory.canonicalize()?.join(&id);
            git(
                workspace,
                &["worktree", "add", "--detach"],
                Some(&path),
                budget,
                cancel,
            )?;
            Some(path)
        } else {
            None
        };
        let mut tools = vec!["read".into()];
        if worktree.is_some() {
            tools.push("edit".into());
        }
        let agent = Arc::new(LiveAgent {
            link,
            sessions,
            task: Task {
                tools,
                cwd: worktree.clone().unwrap_or_else(|| workspace.into()),
                access: "sandboxed".into(),
                ..task.clone()
            },
            worktree,
            state: Mutex::default(),
        });
        if let Err(err) = agent.start(prompt.into(), budget) {
            if let Some(path) = &agent.worktree {
                let _ = git(
                    workspace,
                    &["worktree", "remove"],
                    Some(path),
                    deadline,
                    None,
                );
            }
            return Err(err);
        }
        let status = agent.status().to_string();
        agents.insert(id, agent);
        return Ok(status);
    }
    let id = field("agent_id", 64)?;
    let agent = agents
        .get(id)
        .filter(|agent| owned(agent))
        .cloned()
        .ok_or_else(|| error("background agent not found in this session"))?;
    match action {
        "send" => {
            if agent.worktree.is_some() && !task.tools.iter().any(|group| group == "edit") {
                return Err(error(
                    "resuming a write-capable agent requires the edit tool group",
                ));
            }
            if agent.state.lock().unwrap().cancel.is_none()
                && agents
                    .values()
                    .filter(|agent| owned(agent) && agent.state.lock().unwrap().cancel.is_some())
                    .count()
                    >= 4
            {
                return Err(error("four agents are already running in this session"));
            }
            agent.start(field("prompt", 20_000)?.into(), budget)?;
        }
        "diff" | "close" => {
            if agent.state.lock().unwrap().cancel.is_some() {
                return Err(error("wait for the agent to finish first"));
            }
            match (&agent.worktree, action) {
                (Some(checkout), "diff") => {
                    git(
                        checkout,
                        &["add", "--intent-to-add", "--", "."],
                        None,
                        deadline,
                        cancel,
                    )?;
                    let patch = git(
                        checkout,
                        &[
                            "diff",
                            "--no-ext-diff",
                            "--no-textconv",
                            "--binary",
                            "HEAD",
                            "--",
                        ],
                        None,
                        deadline,
                        cancel,
                    )?;
                    return Ok(patch);
                }
                (Some(checkout), _) => {
                    git(
                        workspace,
                        &["worktree", "remove"],
                        Some(checkout),
                        deadline,
                        cancel,
                    )?;
                }
                (None, "diff") => return Err(error("this agent has no worktree")),
                _ => {}
            }
            agents.remove(id);
            return Ok("Agent closed.".into());
        }
        "status" | "wait" => {}
        "interrupt" => {
            if let Some(cancel) = &agent.state.lock().unwrap().cancel {
                cancel.cancel();
            }
        }
        _ => return Err(error("unknown agent action")),
    }
    drop(agents);
    if action == "wait" {
        let until = deadline.min(
            Instant::now()
                + Duration::from_secs(args["wait_seconds"].as_u64().unwrap_or(5).min(30)),
        );
        while agent.state.lock().unwrap().cancel.is_some() {
            if let Some(cancel) = cancel {
                cancel.check()?;
            }
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }
    Ok(agent.status().to_string())
}

#[cfg(unix)]
pub(super) fn stop_live(workspace: &Path, parent: &str) {
    let mut agents = AGENTS.lock().unwrap();
    agents.retain(|_, agent| {
        if agent.link.workspace != workspace || agent.link.parent != parent {
            return true;
        }
        if let Some(cancel) = &agent.state.lock().unwrap().cancel {
            cancel.cancel();
        }
        false
    });
}

fn git(
    workspace: &Path,
    args: &[&str],
    path: Option<&Path>,
    deadline: Instant,
    cancel: Option<&Cancellation>,
) -> io::Result<String> {
    let exe = scheduler::find("git").ok_or_else(|| error("agent worktrees require Git"))?;
    let mut command = Command::new(exe);
    command
        .current_dir(workspace)
        .env_clear()
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args);
    if let Some(path) = path {
        command.arg(path);
    }
    let output = scheduler::capture_limited(
        &mut command,
        deadline.saturating_duration_since(Instant::now()),
        std::process::Stdio::null(),
        256 * 1024 + 1,
        cancel,
        None,
    )?;
    if !output.status.success() {
        return Err(error(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    if output.stdout.len() > 256 * 1024 {
        return Err(error(
            "agent diff exceeds 256 KiB; inspect the worktree directly",
        ));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

pub(crate) fn interrupt_writers(workspace: &Path, parent: &str) {
    let agents = AGENTS.lock().unwrap();
    for agent in agents.values().filter(|agent| {
        agent.link.workspace == workspace && agent.link.parent == parent && agent.worktree.is_some()
    }) {
        if let Some(cancel) = &agent.state.lock().unwrap().cancel {
            cancel.cancel();
        }
    }
}
