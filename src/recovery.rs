use crate::{
    identity,
    routines::native_tools::{open_workspace_path, read_at, write_at},
    sessions, storage, workspace_path,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_FILE: usize = 4 * 1024 * 1024;
const MAX_TURN: usize = 24 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Change {
    before: Option<String>,
    after: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Record {
    files: BTreeMap<PathBuf, Change>,
    commands: Vec<String>,
    #[serde(default)]
    notices: Vec<String>,
}

pub struct Turn {
    directory: PathBuf,
    path: PathBuf,
    record: Record,
}

fn error(text: impl Into<String>) -> io::Error {
    io::Error::other(text.into())
}

fn directory(workspace: &Path, session: &str) -> io::Result<PathBuf> {
    let workspace = workspace.canonicalize()?;
    let key = identity::key(format!("{}\0{session}", workspace.display()).as_bytes());
    Ok(sessions::data_dir()?.join("checkpoints-rust").join(key))
}

fn lock(directory: &Path) -> io::Result<File> {
    fs::create_dir_all(directory)?;
    let lock = storage::private_file()
        .create(true)
        .open(directory.join(".lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

impl Turn {
    pub fn new(workspace: &Path, session: &str) -> io::Result<Self> {
        let directory = directory(workspace, session)?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = directory.join(format!("{timestamp:025}-{}.json", uuid::Uuid::new_v4()));
        Ok(Self {
            directory,
            path,
            record: Record::default(),
        })
    }

    // Hold the session journal lock from the initial snapshot through the tool and its final snapshot.
    pub fn snapshot(
        &self,
        workspace: &Path,
        name: &str,
        args: &Value,
        deadline: std::time::Instant,
    ) -> io::Result<Option<Pending>> {
        let mut paths = Vec::new();
        let patch_paths;
        let command = match name {
            "write_file" | "edit_file" | "browser_screenshot" => {
                paths.extend(args["path"].as_str());
                None
            }
            "apply_patch" => {
                patch_paths = crate::routines::native_tools::patch_paths(
                    workspace,
                    args["patch"]
                        .as_str()
                        .ok_or_else(|| error("expected patch"))?,
                    deadline.saturating_duration_since(std::time::Instant::now()),
                )?;
                paths.extend(patch_paths.iter().map(String::as_str));
                None
            }
            "edit_files" => {
                paths.extend(
                    args["edits"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(50)
                        .filter_map(|row| row["path"].as_str()),
                );
                None
            }
            "run_command" | "start_process" => args["command"]
                .as_str()
                .map(|command| command.chars().take(240).collect()),
            _ => None,
        };
        if paths.is_empty() && command.is_none() {
            return Ok(None);
        }
        let lock = lock(&self.directory)?;
        let mut files = BTreeMap::new();
        let mut size = 0;
        for value in paths {
            let Ok(path) = workspace_path::resolve(workspace, value, true) else {
                continue;
            };
            if files.contains_key(&path) {
                continue;
            }
            let bytes = read(workspace, &path)?;
            size += bytes.as_ref().map_or(0, Vec::len);
            if size > MAX_TURN {
                return Err(error("file changes exceed the recoverable size limit"));
            }
            files.insert(path, bytes);
        }
        Ok(Some(Pending {
            _lock: lock,
            files,
            command,
        }))
    }

    pub fn finish(
        &mut self,
        workspace: &Path,
        pending: Pending,
        change: &mut ObserveChange<'_>,
    ) -> io::Result<()> {
        let Pending {
            _lock,
            files,
            command,
        } = pending;
        if let Some(command) = command
            && self.record.commands.len() < 20
        {
            self.record.commands.push(command);
        }
        for (path, before) in files {
            let after = read(workspace, &path)?;
            if before == after {
                continue;
            }
            change(
                path.strip_prefix(workspace).unwrap_or(&path),
                before.as_deref(),
                after.as_deref(),
            );
            let after = after.as_deref().map(digest);
            let previous = before.as_deref().map(digest);
            if let Some(change) = self.record.files.get_mut(&path)
                && change.after == previous
            {
                change.after = after;
            } else {
                self.record.files.insert(
                    path,
                    Change {
                        before: before.map(|bytes| STANDARD.encode(bytes)),
                        after,
                    },
                );
            }
        }
        if self.record.files.is_empty() && self.record.commands.is_empty() {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&self.record)?;
        storage::replace(&self.path, &bytes, || Ok(()))?;
        self.prune()
    }

    fn prune(&self) -> io::Result<()> {
        let mut paths = records(&self.directory)?;
        while paths.len() > 20 {
            fs::remove_file(paths.remove(0))?;
        }
        Ok(())
    }
}

pub type ObserveChange<'a> = dyn FnMut(&Path, Option<&[u8]>, Option<&[u8]>) + 'a;

pub struct Pending {
    _lock: File,
    files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    command: Option<String>,
}

fn records(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && entry.path().extension().is_some_and(|ext| ext == "json")
        })
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}

fn read(workspace: &Path, path: &Path) -> io::Result<Option<Vec<u8>>> {
    let parent = path
        .parent()
        .ok_or_else(|| error("checkpoint path has no directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| error("checkpoint path has no file name"))?;
    match open_workspace_path(workspace, parent)
        .and_then(|directory| read_at(&directory, name, MAX_FILE))
    {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn digest(bytes: &[u8]) -> String {
    STANDARD.encode(identity::sha256(bytes))
}

fn import_legacy(directory: &Path, workspace: &Path, session: &str) -> io::Result<Option<PathBuf>> {
    let id = session
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if id.is_empty() || matches!(id.as_str(), "." | "..") {
        return Ok(None);
    }
    let legacy = sessions::data_dir()?.join("checkpoints").join(id);
    let entries = match fs::read_dir(&legacy) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let latest = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let index = entry.file_name().to_str()?.parse::<u64>().ok()?;
            let marker = directory.join(format!(".legacy-{index}"));
            (!marker.exists()).then_some((index, entry.path(), marker))
        })
        .max_by_key(|(index, _, _)| *index);
    let Some((index, turn, marker)) = latest else {
        return Ok(None);
    };
    let value: Value = serde_json::from_slice(&fs::read(turn.join("index.json"))?)?;
    let mut record = Record::default();
    record.commands.extend(
        value["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .take(20)
            .filter_map(Value::as_str)
            .map(|command| command.chars().take(240).collect()),
    );
    for row in value["files"].as_array().into_iter().flatten().take(128) {
        let Some(path) = row["path"].as_str().map(PathBuf::from) else {
            continue;
        };
        if !path.starts_with(workspace) || path == workspace || !path.is_absolute() {
            record.notices.push(format!(
                "Skipped {} (outside the current workspace)",
                path.display()
            ));
            continue;
        }
        let Some(after) = row["after"]
            .as_str()
            .filter(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        else {
            record.notices.push(format!(
                "Skipped {} (legacy checkpoint has no verified final version)",
                path.display()
            ));
            continue;
        };
        let hash = (0..after.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&after[index..index + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        let before = if row["existed"] == true {
            let blob = row["blob"].as_str().filter(|name| {
                name.strip_suffix(".bin").is_some_and(|digits| {
                    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
                })
            });
            let Some(blob) = blob else {
                record.notices.push(format!(
                    "Skipped {} (legacy checkpoint did not keep a copy)",
                    path.display()
                ));
                continue;
            };
            let directory = File::open(&turn)?;
            Some(STANDARD.encode(read_at(&directory, std::ffi::OsStr::new(blob), MAX_FILE)?))
        } else {
            None
        };
        record.files.insert(
            path,
            Change {
                before,
                after: Some(STANDARD.encode(hash)),
            },
        );
    }
    let path = directory.join(format!("legacy-{index:020}.json"));
    storage::replace(&path, &serde_json::to_vec(&record)?, || Ok(()))?;
    if let Err(err) = storage::replace(&marker, b"Imported\n", || Ok(())) {
        let _ = fs::remove_file(&path);
        return Err(err);
    }
    Ok(Some(path))
}

pub fn undo(workspace: &Path, session: &str) -> io::Result<(String, bool)> {
    let workspace = workspace.canonicalize()?;
    let directory = directory(&workspace, session)?;
    let _lock = lock(&directory)?;
    let existing = records(&directory)?.pop();
    let path = match existing {
        Some(path) => path,
        None => match import_legacy(&directory, &workspace, session)? {
            Some(path) => path,
            None => return Ok(("Nothing to undo in this session.".into(), false)),
        },
    };
    let mut record: Record = serde_json::from_slice(&fs::read(&path)?)?;
    let mut messages = std::mem::take(&mut record.notices);
    let mut changed = false;
    let files = record.files.keys().cloned().collect::<Vec<_>>();
    for file in files {
        let change = &record.files[&file];
        let display = file.strip_prefix(&workspace).unwrap_or(&file);
        let result = (|| {
            let checked = workspace_path::resolve(
                &workspace,
                file.to_str()
                    .ok_or_else(|| error("invalid checkpoint path"))?,
                true,
            )?;
            if checked != file {
                return Err(error("path changed or points elsewhere"));
            }
            let current = read(&workspace, &file)?;
            if current.as_deref().map(digest) != change.after {
                return Err(error("file changed again after the turn"));
            }
            let parent = open_workspace_path(&workspace, file.parent().unwrap())?;
            let name = file.file_name().unwrap();
            if let Some(before) = &change.before {
                let bytes = STANDARD.decode(before).map_err(io::Error::other)?;
                write_at(&parent, name, &bytes)?;
                Ok("Restored")
            } else if current.is_some() {
                #[cfg(windows)]
                crate::routines::native_tools::remove_at(&parent, name)?;
                #[cfg(unix)]
                {
                    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
                    let name = std::ffi::CString::new(name.as_bytes())?;
                    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok("Removed")
            } else {
                Ok("Already absent")
            }
        })();
        match result {
            Ok(action) => {
                changed |= action != "Already absent";
                messages.push(format!("{action} {}", display.display()));
                record.files.remove(&file);
                storage::replace(&path, &serde_json::to_vec(&record)?, || Ok(()))?;
            }
            Err(err) => {
                messages.push(format!("Skipped {} ({err})", display.display()));
            }
        }
    }
    for command in &record.commands {
        messages.push(format!(
            "Shell command requires manual verification: {command}"
        ));
    }
    record.commands.clear();
    if record.files.is_empty() {
        fs::remove_file(path)?;
    } else {
        storage::replace(&path, &serde_json::to_vec(&record)?, || Ok(()))?;
    }
    if messages.is_empty() {
        messages.push("Nothing to undo in this turn.".into());
    }
    Ok((messages.join("\n"), changed))
}
