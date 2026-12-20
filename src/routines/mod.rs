mod commands;
mod delegation;
pub(crate) use delegation::interrupt_writers;
pub use delegation::{profiles, session_tree};
mod interactive;
pub use interactive::InteractiveTools;
pub(crate) mod extensions;
mod language_tools;
pub(crate) mod native_tools;
#[cfg(unix)]
mod runner;
pub(crate) mod scheduler;
mod web_tools;

pub use commands::{Host, command_args, dispatch, headless, tool_groups};
#[cfg(unix)]
pub use runner::task_cli;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
pub const GROUPS: [&str; 6] = ["read", "edit", "commands", "web", "mcp", "agents"];

fn error(text: impl Into<String>) -> io::Error {
    io::Error::other(text.into())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct Schedule {
    kind: String,
    minutes: u32,
    hour: u32,
    minute: u32,
    weekday: usize,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            kind: "daily".into(),
            minutes: 60,
            hour: 9,
            minute: 0,
            weekday: 0,
        }
    }
}

#[cfg(unix)]
impl Schedule {
    fn parse(text: &str) -> io::Result<Self> {
        use std::sync::LazyLock;
        static INTERVAL: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"^every\s+([0-9]+)\s*(m|min|mins|minutes?|h|hr|hrs|hours?)$")
                .unwrap()
        });
        static CALENDAR: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r"^(?:(?:daily\s+)?at\s+|daily\s+|(?:every\s+)?([a-z]{3,9})\s+at\s+)([0-9]{1,2}):([0-9]{2})$",
            )
            .unwrap()
        });
        let text = text.trim().to_ascii_lowercase();
        let mut schedule = Self::default();
        match text.as_str() {
            "" => return Err(error("no schedule given")),
            "boot" | "startup" | "at boot" | "at startup" | "login" => {
                schedule.kind = "boot".into()
            }
            "hourly" => schedule.kind = text,
            "daily" => {}
            _ => {
                if let Some(fields) = INTERVAL.captures(&text) {
                    let minutes = fields[1]
                        .parse::<u32>()
                        .unwrap_or(u32::MAX)
                        .saturating_mul(if fields[2].starts_with('h') { 60 } else { 1 });
                    if minutes == 0 {
                        return Err(error("interval must be at least 1 minute"));
                    }
                    if minutes > 43_200 {
                        return Err(error("interval is too long; use a daily schedule"));
                    }
                    schedule.kind = "interval".into();
                    schedule.minutes = minutes;
                    return Ok(schedule);
                }
                if let Some(fields) = CALENDAR.captures(&text) {
                    let day = fields.get(1).map(|name| name.as_str());
                    let weekday =
                        day.and_then(|day| DAYS.iter().position(|key| day.starts_with(key)));
                    if let Some(weekday) = weekday {
                        schedule.kind = "weekly".into();
                        schedule.weekday = weekday;
                    }
                    if day.is_none() || day == Some("daily") || weekday.is_some() {
                        schedule.hour = fields[2].parse().unwrap();
                        schedule.minute = fields[3].parse().unwrap();
                        if schedule.hour > 23 || schedule.minute > 59 {
                            return Err(error("time must be between 00:00 and 23:59"));
                        }
                        return Ok(schedule);
                    }
                }
                return Err(error(
                    "could not read that schedule; try 'every 30m', 'hourly', 'daily at 09:00', 'mon at 18:30' or 'at startup'",
                ));
            }
        }
        Ok(schedule)
    }

    fn describe(&self) -> String {
        match self.kind.as_str() {
            "interval" if self.minutes.is_multiple_of(60) => {
                format!("every {}h", self.minutes / 60)
            }
            "interval" => format!("every {}m", self.minutes),
            "hourly" => "hourly".into(),
            "boot" => "at startup".into(),
            "weekly" => format!(
                "every {} at {:02}:{:02}",
                DAYS[self.weekday], self.hour, self.minute
            ),
            _ => format!("daily at {:02}:{:02}", self.hour, self.minute),
        }
    }

    fn valid(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "interval" | "daily" | "hourly" | "weekly" | "boot"
        ) && (1..=43_200).contains(&self.minutes)
            && self.hour < 24
            && self.minute < 60
            && self.weekday < 7
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Task {
    id: String,
    name: String,
    prompt: String,
    cwd: PathBuf,
    schedule: Schedule,
    provider: String,
    model: String,
    created: f64,
    enabled: bool,
    retries: u32,
    retry_delay: u32,
    timeout: u32,
    allow_overlap: bool,
    timezone: String,
    env: BTreeMap<String, String>,
    access: String,
    tools: Vec<String>,
    mcp_servers: Vec<String>,
    skills: Option<Vec<String>>,
    workspace: String,
    run_signed_out: bool,
    signed_out_logon: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl Default for Task {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            prompt: String::new(),
            cwd: PathBuf::new(),
            schedule: Schedule::default(),
            provider: String::new(),
            model: String::new(),
            created: 0.0,
            enabled: true,
            retries: 0,
            retry_delay: 30,
            timeout: 3600,
            allow_overlap: false,
            timezone: "local".into(),
            env: BTreeMap::new(),
            access: "sandboxed".into(),
            tools: GROUPS.map(str::to_owned).into(),
            mcp_servers: Vec::new(),
            skills: None,
            workspace: "project".into(),
            run_signed_out: false,
            signed_out_logon: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

#[cfg(unix)]
impl Task {
    fn unit(&self) -> String {
        format!("eirene-{}", self.id)
    }

    fn budget(&self) -> u64 {
        u64::from((self.retries + 1) * self.timeout + self.retries * self.retry_delay) + 300
    }

    fn normalize(&mut self) {
        self.retries = self.retries.min(10);
        self.retry_delay = self.retry_delay.min(3600);
        self.timeout = if self.timeout == 0 {
            3600
        } else {
            self.timeout.clamp(60, 86400)
        };
        if self.access != "full-access" {
            self.access = "sandboxed".into();
        }
        if self.workspace != "worktree" {
            self.workspace = "project".into();
        }
        self.tools = GROUPS
            .into_iter()
            .filter(|group| *group == "read" || self.tools.iter().any(|entry| entry == group))
            .map(str::to_owned)
            .collect();
        self.env.retain(|key, value| {
            let mut chars = key.bytes();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && !matches!(
                    key.as_str(),
                    "EIRENE_HOME" | "PYTHONPATH" | "PYTHONHOME" | "LD_PRELOAD"
                )
                && value.len() <= 10_000
                && !value.contains('\0')
        });
    }
}

#[cfg(unix)]
fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn home() -> io::Result<PathBuf> {
    std::path::absolute(crate::sessions::data_dir()?)
}

#[cfg(unix)]
fn name_is_safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

#[cfg(unix)]
fn tasks() -> io::Result<Vec<Task>> {
    let path = home()?.join("tasks.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::other(format!("could not read {}: {error}", path.display())))?;
    let records = value
        .as_array()
        .or_else(|| value["tasks"].as_array())
        .ok_or_else(|| error("tasks.json has no routine list"))?;
    records
        .iter()
        .filter(|row| row["id"].as_str().is_some_and(name_is_safe))
        .map(|row| {
            let mut row = row.clone();
            if let Some(fields) = row.as_object_mut() {
                fields.retain(|key, value| key == "skills" || !value.is_null());
            }
            let mut task: Task = serde_json::from_value(row)?;
            if !task.schedule.valid() {
                return Err(error(format!("invalid schedule for {}", task.id)));
            }
            task.normalize();
            Ok(task)
        })
        .collect()
}

#[cfg(unix)]
fn save(tasks: &[Task]) -> io::Result<()> {
    let home = home()?;
    fs::create_dir_all(&home)?;
    crate::storage::replace(
        &home.join("tasks.json"),
        &serde_json::to_vec_pretty(&json!({
            "version": 3, "tasks": tasks,
        }))?,
        || Ok(()),
    )
}

// All Rust mutations take the same lock, including the OS scheduler change.
#[cfg(unix)]
fn edit_lock() -> io::Result<File> {
    let home = home()?;
    fs::create_dir_all(&home)?;
    let file = crate::storage::private_file()
        .create(true)
        .open(home.join("tasks.lock"))?;
    #[cfg(windows)]
    file.lock()?;
    #[cfg(unix)]
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[cfg(unix)]
fn history_path(task: &Task) -> io::Result<PathBuf> {
    Ok(home()?.join("task-runs").join(format!("{}.jsonl", task.id)))
}

#[cfg(unix)]
fn history(task: &Task) -> Vec<Value> {
    let Ok(file) = history_path(task).and_then(File::open) else {
        return Vec::new();
    };
    let mut rows = VecDeque::with_capacity(100);
    for line in io::BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if !value.is_object() {
            continue;
        }
        if rows.len() == 100 {
            rows.pop_front();
        }
        rows.push_back(value);
    }
    rows.into()
}

#[cfg(unix)]
fn record(task: &Task, event: &str, mut details: Value) -> io::Result<()> {
    let path = history_path(task)?;
    fs::create_dir_all(path.parent().unwrap())?;
    details["event"] = json!(event);
    details["ts"] = json!(now());
    let mut bytes = serde_json::to_vec(&details)?;
    bytes.push(b'\n');
    let mut file = crate::storage::private_file()
        .create(true)
        .append(true)
        .open(path)?;
    #[cfg(windows)]
    file.lock()?;
    #[cfg(unix)]
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    file.write_all(&bytes)?;
    file.sync_data()
}

#[cfg(unix)]
fn outputs(task: &Task) -> io::Result<PathBuf> {
    Ok(home()?.join("task-outputs").join(&task.id))
}

#[cfg(unix)]
fn copies(task: &Task) -> io::Result<PathBuf> {
    Ok(home()?.join("task-worktrees").join(&task.id))
}

#[cfg(unix)]
fn activity(task: &Task, shared: bool) -> io::Result<File> {
    let dir = home()?.join("task-locks");
    fs::create_dir_all(&dir)?;
    let file = crate::storage::private_file()
        .create(true)
        .open(dir.join(format!("{}.active", task.id)))?;
    #[cfg(windows)]
    if shared {
        file.lock_shared()?;
    } else {
        file.try_lock().map_err(io::Error::from)?;
    }
    #[cfg(unix)]
    let operation = if shared {
        libc::LOCK_SH
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    #[cfg(unix)]
    if unsafe { libc::flock(file.as_raw_fd(), operation) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            return Err(io::Error::other("wait for the active routine"));
        }
        return Err(error);
    }
    Ok(file)
}

#[cfg(unix)]
fn run_lock_path(task: &Task) -> io::Result<PathBuf> {
    Ok(home()?.join("task-locks").join(format!("{}.lock", task.id)))
}

#[cfg(unix)]
struct RunLock {
    path: PathBuf,
    file: File,
}

#[cfg(unix)]
impl RunLock {
    fn acquire(task: &Task) -> io::Result<Option<Self>> {
        let _lock = edit_lock()?;
        let path = run_lock_path(task)?;
        fs::create_dir_all(path.parent().unwrap())?;
        #[cfg(unix)]
        if let Ok(file) = File::open(&path) {
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let error = io::Error::last_os_error();
                return if error.kind() == io::ErrorKind::WouldBlock {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
            let stale = file
                .metadata()?
                .modified()?
                .elapsed()
                .unwrap_or_default()
                .as_secs()
                > task.budget();
            let gone = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|value| value["pid"].as_i64())
                .and_then(|pid| i32::try_from(pid).ok())
                .is_some_and(|pid| {
                    pid > 0
                        && unsafe { libc::kill(pid, 0) } != 0
                        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                });
            if stale || gone {
                fs::remove_file(&path)?;
            }
        }
        #[cfg(windows)]
        let mut options = crate::storage::private_file();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0).custom_flags(0x04000000);
        }
        #[cfg(unix)]
        let mut options = crate::storage::private_file();
        let file = match options.create_new(true).open(&path) {
            #[cfg(windows)]
            Err(e) if e.raw_os_error() == Some(32) => return Ok(None),
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut lock = Self { path, file };
        #[cfg(unix)]
        if unsafe { libc::flock(lock.file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        serde_json::to_writer(
            &mut lock.file,
            &json!({"pid": std::process::id(), "started": now()}),
        )?;
        Ok(Some(lock))
    }
}

#[cfg(unix)]
impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn git(cwd: &Path, args: &[&str]) -> io::Result<String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    scheduler::checked(&mut command, Duration::from_secs(120))
}

#[cfg(unix)]
fn repository(cwd: &Path) -> Option<PathBuf> {
    git(cwd, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(PathBuf::from)
}

#[cfg(unix)]
fn clone_workspace(task: &Task, run: &str) -> io::Result<(PathBuf, PathBuf, String)> {
    let original = task.cwd.canonicalize()?;
    let root = repository(&original)
        .ok_or_else(|| error("an isolated git workspace needs a repository"))?;
    let base = git(&root, &["rev-parse", "HEAD"])?;
    let target = copies(task)?.join(run);
    fs::create_dir_all(target.parent().unwrap())?;
    let result = (|| {
        git(
            target.parent().unwrap(),
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "clone",
                "--quiet",
                "--no-hardlinks",
                "--no-checkout",
                "--",
                &root.to_string_lossy(),
                &target.to_string_lossy(),
            ],
        )?;
        git(
            &target,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "checkout",
                "--quiet",
                "-b",
                &format!("eirene/{run}"),
                &base,
            ],
        )?;
        git(&target, &["remote", "remove", "origin"])?;
        for key in ["user.name", "user.email"] {
            if let Ok(value) = git(&root, &["config", key]) {
                git(&target, &["config", key, &value])?;
            }
        }
        Ok((
            target.join(original.strip_prefix(&root).map_err(io::Error::other)?),
            target.clone(),
            base,
        ))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&target);
    }
    result
}

#[cfg(unix)]
fn kept(task: &Task) -> io::Result<Vec<PathBuf>> {
    let mut active = std::collections::BTreeSet::new();
    for row in history(task) {
        if let Some(run) = row["run"].as_str() {
            match row["event"].as_str() {
                Some("started") => {
                    active.insert(run.to_owned());
                }
                Some("finished") => {
                    active.remove(run);
                }
                _ => {}
            }
        }
    }
    let running = task.allow_overlap || run_lock_path(task)?.exists();
    let mut found = match fs::read_dir(copies(task)?) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter(|entry| {
                !running || !active.contains(entry.file_name().to_string_lossy().as_ref())
            })
            .map(|entry| entry.path())
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    found.sort();
    Ok(found)
}

#[cfg(unix)]
fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(unix)]
pub(crate) fn routine_counts() -> io::Result<(usize, usize, usize)> {
    let saved = tasks()?;
    let enabled = saved.iter().filter(|task| task.enabled);
    let missing = enabled.clone().filter(|task| !task.cwd.is_dir()).count();
    Ok((saved.len(), enabled.count(), missing))
}
