use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Paused,
    Blocked,
    Complete,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Goal {
    id: String,
    pub objective: String,
    pub status: Status,
    summary: String,
}

impl Goal {
    pub fn display(&self) -> String {
        let label = match self.status {
            Status::Active => "Active",
            Status::Paused => "Paused",
            Status::Blocked => "Blocked",
            Status::Complete => "Complete",
        };
        let mut text = format!("Goal · {label}\n{}", self.objective);
        if !self.summary.is_empty() {
            text.push('\n');
            text.push_str(&self.summary);
        }
        text
    }

    pub fn footer(&self) -> Option<String> {
        let status = match self.status {
            Status::Active => "Goal",
            Status::Paused => "Goal paused",
            Status::Blocked => "Goal blocked",
            Status::Complete => return None,
        };
        let objective = self
            .objective
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Some(format!("{status} · {objective}"))
    }

    pub fn guidance(&self) -> String {
        format!(
            "Active session goal: {}\nWork toward the objective under the current instructions and permissions. Use update_goal with complete only after verifying the outcome. Use blocked with the specific blocker when you need user input or cannot proceed.",
            self.objective
        )
    }
}

pub fn args(input: &str) -> Option<&str> {
    let (name, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    name.eq_ignore_ascii_case("/goal").then(|| args.trim())
}

fn path(workspace: &Path, session: &str) -> io::Result<PathBuf> {
    let root = workspace.canonicalize()?;
    let identity = format!("{}\0{session}", root.display());
    Ok(crate::sessions::data_dir()?.join("goals").join(format!(
        "{}.json",
        crate::identity::key(identity.as_bytes())
    )))
}

fn read(path: &Path) -> io::Result<Option<Goal>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn load(workspace: &Path, session: &str) -> io::Result<Option<Goal>> {
    read(&path(workspace, session)?)
}

fn change(
    workspace: &Path,
    session: &str,
    mutate: impl FnOnce(Option<Goal>) -> io::Result<Option<Goal>>,
) -> io::Result<Option<Goal>> {
    let file = path(workspace, session)?;
    fs::create_dir_all(file.parent().expect("goal has a parent directory"))?;
    let lock = crate::storage::private_file()
        .create(true)
        .open(file.with_extension("lock"))?;
    lock.lock()?;
    let goal = mutate(read(&file)?)?;
    if let Some(goal) = &goal {
        crate::storage::replace(&file, &serde_json::to_vec(goal)?, || Ok(()))?;
    } else if let Err(error) = fs::remove_file(&file)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    Ok(goal)
}

pub struct CommandResult {
    pub text: String,
    pub prompt: Option<String>,
    pub stop: bool,
}

pub fn command(
    workspace: &Path,
    session: &str,
    args: &str,
    running: bool,
) -> io::Result<CommandResult> {
    let (action, remainder) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let remainder = remainder.trim();
    let required = || io::Error::other("No goal in this session. Use /goal OBJECTIVE.");
    if args.is_empty() || args == "status" {
        return Ok(CommandResult {
            text: load(workspace, session)?.map_or_else(
                || "No goal in this session. Use /goal OBJECTIVE.".into(),
                |goal| goal.display(),
            ),
            prompt: None,
            stop: false,
        });
    }
    let mut start = false;
    let mut stop = false;
    let result = change(workspace, session, |previous| match (action, remainder) {
        ("pause" | "resume" | "clear", extra) if !extra.is_empty() => {
            Err(io::Error::other(format!("use /goal {action}")))
        }
        ("clear", _) => {
            stop = previous.is_some_and(|goal| goal.status == Status::Active);
            Ok(None)
        }
        ("pause", _) => {
            let mut goal = previous.ok_or_else(required)?;
            if goal.status == Status::Active {
                goal.status = Status::Paused;
                stop = true;
            }
            Ok(Some(goal))
        }
        ("resume", _) => {
            if running {
                return Err(io::Error::other(
                    "Wait for the current turn to finish before resuming the goal.",
                ));
            }
            let mut goal = previous.ok_or_else(required)?;
            if goal.status == Status::Complete {
                return Err(io::Error::other(
                    "This goal is complete. Set a new objective or edit it.",
                ));
            }
            goal.status = Status::Active;
            goal.summary.clear();
            start = true;
            Ok(Some(goal))
        }
        (action, _) => {
            if running && action != "edit" {
                return Err(io::Error::other(
                    "Use /goal edit OBJECTIVE to change a running goal.",
                ));
            }
            let objective = if matches!(action, "set" | "edit") {
                remainder
            } else {
                args
            };
            if objective.is_empty() || objective.chars().count() > 4000 {
                return Err(io::Error::other(
                    "A goal objective must be 1 to 4,000 characters.",
                ));
            }
            if action == "edit" && previous.is_none() {
                return Err(required());
            }
            let status =
                if action == "edit" && previous.is_some_and(|goal| goal.status != Status::Active) {
                    Status::Paused
                } else {
                    Status::Active
                };
            start = status == Status::Active;
            Ok(Some(Goal {
                id: uuid::Uuid::new_v4().to_string(),
                objective: objective.into(),
                status,
                summary: String::new(),
            }))
        }
    })?;
    Ok(CommandResult {
        text: result
            .as_ref()
            .map_or_else(|| "Goal cleared.".into(), Goal::display),
        prompt: result.filter(|_| start).map(|goal| goal.objective),
        stop,
    })
}

pub fn specs() -> [Value; 2] {
    [
        json!({"name":"get_goal","description":"Read this session's goal and status.","parameters":{"type":"object","properties":{}}}),
        json!({"name":"update_goal","description":"Complete the active goal after verifying it, or mark it blocked if you need user input. The summary will be saved with the goal.","parameters":{"type":"object","properties":{
            "status":{"type":"string","enum":["complete","blocked"]},
            "summary":{"type":"string","maxLength":2000}
        },"required":["status","summary"]}}),
    ]
}

pub fn update(workspace: &Path, session: &str, goal: &Goal, args: &Value) -> io::Result<String> {
    let status = match args["status"].as_str() {
        Some("complete") => Status::Complete,
        Some("blocked") => Status::Blocked,
        _ => return Err(io::Error::other("expected complete or blocked")),
    };
    let summary = args["summary"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.chars().count() <= 2000)
        .ok_or_else(|| io::Error::other("provide verification evidence or describe the blocker"))?;
    let result = change(workspace, session, |current| {
        let mut current = current
            .filter(|current| current.id == goal.id && current.status == Status::Active)
            .ok_or_else(|| io::Error::other("This goal is no longer active."))?;
        current.status = status;
        current.summary = summary.into();
        Ok(Some(current))
    })?;
    Ok(result.expect("updated goal exists").display())
}

pub fn is_active(workspace: &Path, session: &str, goal: &Goal) -> io::Result<bool> {
    Ok(load(workspace, session)?
        .is_some_and(|current| current.id == goal.id && current.status == Status::Active))
}

pub fn pause_unfinished(workspace: &Path, session: &str, goal: &Goal) -> io::Result<()> {
    change(workspace, session, |mut current| {
        if let Some(active) = &mut current
            && active.id == goal.id
            && active.status == Status::Active
        {
            active.status = Status::Paused;
            active.summary =
                "The turn ended before the goal was completed. Use /goal resume to continue."
                    .into();
        }
        Ok(current)
    })?;
    Ok(())
}
