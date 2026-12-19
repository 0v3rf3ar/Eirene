use serde::Deserialize;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Plan {
    objective: String,
    steps: Vec<Step>,
    notes: String,
}

#[derive(Deserialize)]
struct Step {
    #[serde(alias = "step")]
    text: String,
    #[serde(default)]
    status: Status,
    #[serde(default)]
    verification: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Pending,
    InProgress,
    Completed,
    Blocked,
}

pub fn render(workspace: &Path, id: Option<&str>) -> io::Result<String> {
    let Some(path) = path(workspace, id)? else {
        return Ok("no active plan".into());
    };
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok("no active plan".into()),
        Err(error) => return Err(error),
    };
    let plan: Plan = serde_json::from_slice(&raw)?;
    if plan.objective.is_empty() && plan.steps.is_empty() {
        return Ok("no active plan".into());
    }
    let objective = if plan.objective.is_empty() {
        "(not set)"
    } else {
        &plan.objective
    };
    let mut lines = vec![format!("Objective: {objective}")];
    for (index, step) in plan.steps.iter().enumerate() {
        let marker = match step.status {
            Status::Pending => "[ ]",
            Status::InProgress => "[>]",
            Status::Completed => "[x]",
            Status::Blocked => "[!]",
        };
        let text = step.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut line = format!(
            "{}. {marker} {}",
            index + 1,
            text.chars().take(500).collect::<String>()
        );
        if !step.verification.trim().is_empty() {
            let verification: String = step.verification.trim().chars().take(500).collect();
            line.push_str(&format!(" — verify: {verification}"));
        }
        lines.push(line);
    }
    if !plan.notes.is_empty() {
        lines.push(format!("Notes: {}", plan.notes));
    }
    Ok(lines.join("\n"))
}

pub fn clear(workspace: &Path, id: Option<&str>) -> io::Result<()> {
    match path(workspace, id)?.map(fs::remove_file) {
        None | Some(Ok(())) => Ok(()),
        Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Some(Err(error)) => Err(error),
    }
}

fn path(workspace: &Path, id: Option<&str>) -> io::Result<Option<PathBuf>> {
    let Some(id) = id else { return Ok(None) };
    let directory = crate::sessions::data_dir()?.join("plans");
    if !directory.try_exists()? {
        return Ok(None);
    }
    let root = workspace.canonicalize()?;
    let root = root
        .to_str()
        .ok_or_else(|| io::Error::other("plan workspace must be UTF-8"))?;
    let identity = format!("{root}\0{id}");
    let key = crate::identity::key(identity.as_bytes());
    Ok(Some(directory.join(format!("{key}.json"))))
}

pub fn apply(workspace: &Path, id: &str, args: &serde_json::Value) -> io::Result<String> {
    use serde_json::json;
    let err = |message| io::Error::other(message);
    if args["action"] == "clear" {
        clear(workspace, Some(id))?;
        return Ok("Plan cleared".into());
    }
    fs::create_dir_all(crate::sessions::data_dir()?.join("plans"))?;
    let file = path(workspace, Some(id))?.ok_or_else(|| err("plan path is unavailable"))?;
    let lock = crate::storage::private_file()
        .create(true)
        .open(file.with_extension("lock"))?;
    lock.try_lock()?;
    let updated = match args["action"].as_str() {
        Some("set") => {
            let objective = args["objective"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 4000)
                .ok_or_else(|| err("plan requires an objective"))?;
            let steps = args["steps"]
                .as_array()
                .filter(|items| items.len() <= 50)
                .ok_or_else(|| err("plan requires at most 50 steps"))?;
            if steps.iter().any(|step| {
                step["text"]
                    .as_str()
                    .is_none_or(|s| s.trim().is_empty() || s.len() > 4000)
            }) {
                return Err(err("each plan step requires nonempty text"));
            }
            json!({"objective":objective,"steps":steps,"notes":args["notes"].as_str().unwrap_or_default()})
        }
        Some("status") => {
            let index = args["index"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| n.checked_sub(1))
                .ok_or_else(|| err("plan step index starts at 1"))?;
            let mut previous: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
            let step = previous["steps"]
                .as_array_mut()
                .and_then(|items| items.get_mut(index))
                .ok_or_else(|| err("plan step does not exist"))?;
            step["status"] = args["status"].clone();
            previous
        }
        _ => return Err(err("use plan action set, status or clear")),
    };
    let bytes = serde_json::to_vec_pretty(&updated)?;
    if bytes.len() > 256 * 1024 {
        return Err(err("plan exceeds the size limit"));
    }
    let _: Plan = serde_json::from_slice(&bytes)?;
    crate::storage::replace(&file, &bytes, || Ok(()))?;
    render(workspace, Some(id))
}
