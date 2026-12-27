use crate::storage::{private_file, replace};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Default, Serialize)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub sandbox: String,
    pub turns: usize,
    #[serde(skip)]
    pub modified: Option<SystemTime>,
    #[serde(skip)]
    has_saved_name: bool,
}

#[derive(Serialize)]
pub struct Transcript {
    pub session: Session,
    pub messages: Vec<TranscriptMessage>,
    #[serde(skip)]
    pub model: Option<String>,
    #[serde(skip)]
    pub provider: Option<String>,
    #[serde(skip)]
    pub attachments: std::collections::HashMap<usize, Vec<Value>>,
    #[serde(skip)]
    pub tool_rows: Vec<(usize, SavedTool)>,
    #[serde(skip)]
    pub turn_note: Option<String>,
    #[serde(skip)]
    pub previous_turns: u64,
}

pub struct SavedTool {
    pub summary: String,
    pub output: String,
    pub presentation: Option<Value>,
}

#[derive(Clone, Serialize)]
pub struct TranscriptMessage {
    pub role: &'static str,
    pub content: String,
}

pub struct SavedReply<'a> {
    pub reasoning_effort: &'a str,
    pub fast_mode: bool,
    pub input: &'a str,
    pub response: &'a str,
    pub records: Vec<Value>,
    pub status: &'a str,
    pub files: &'a [Value],
    pub verification: Value,
}

pub fn data_dir() -> io::Result<PathBuf> {
    if let Some(override_dir) = env::var_os("EIRENE_HOME").filter(|path| !path.is_empty()) {
        return expand_home(PathBuf::from(override_dir));
    }
    Ok(user_home()?.join(".local").join("share").join("eirene"))
}

fn user_home() -> io::Result<PathBuf> {
    env::home_dir().ok_or_else(|| io::Error::other("could not determine the home directory"))
}

pub(crate) fn expand_home(path: PathBuf) -> io::Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(suffix) => Ok(user_home()?.join(suffix)),
        Err(_) => Ok(path),
    }
}

pub fn resolve_workspace(path: PathBuf) -> io::Result<PathBuf> {
    let path = expand_home(path)?;
    let resolved = path
        .canonicalize()
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
    if !resolved.is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a directory",
            path.display()
        )));
    }
    Ok(resolved)
}

pub(crate) fn session_files(directory: &Path) -> io::Result<Vec<(SystemTime, PathBuf)>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", directory.display()),
            ));
        }
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "jsonl") {
            continue;
        }
        if let Ok(metadata) = entry.metadata()
            && metadata.is_file()
        {
            files.push((metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
        }
    }
    files.sort_unstable_by(|left, right| right.cmp(left));

    Ok(files)
}

pub fn list(directory: &Path, workspace: Option<&Path>) -> io::Result<Vec<Session>> {
    list_up_to(directory, workspace, usize::MAX)
}

pub fn recent(directory: &Path, workspace: &Path) -> io::Result<Vec<Session>> {
    list_up_to(directory, Some(workspace), 50)
}

pub fn latest(directory: &Path, workspace: &Path) -> io::Result<Option<Session>> {
    Ok(list_up_to(directory, Some(workspace), 1)?.pop())
}

fn list_up_to(
    directory: &Path,
    workspace: Option<&Path>,
    limit: usize,
) -> io::Result<Vec<Session>> {
    let mut rows = Vec::new();
    for (modified, path) in session_files(directory)? {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let id = path.file_stem().unwrap_or_default().to_string_lossy();
        let Ok(row) = read_summary(&id, BufReader::new(file)) else {
            continue;
        };
        if let Some(mut row) = row
            && workspace.is_none_or(|folder| same_workspace(folder, &row.sandbox))
        {
            row.modified = Some(modified);
            rows.push(row);
            if rows.len() == limit {
                break;
            }
        }
    }
    Ok(rows)
}

#[derive(Serialize)]
pub struct SearchHit {
    #[serde(flatten)]
    pub session: Session,
    pub snippets: Vec<String>,
}

pub fn search(
    directory: &Path,
    workspace: Option<&Path>,
    query: &str,
) -> io::Result<Vec<SearchHit>> {
    let needle = normalized(query).to_lowercase();
    let mut hits = Vec::new();
    let mut candidates = 0;
    for (_, path) in session_files(directory)? {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let id = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut snippets = Vec::new();
        let Ok(Some(session)) = read_session(&id, BufReader::new(file), |record| {
            if needle.is_empty()
                || snippets.len() == 2
                || !matches!(field(record, "t"), "user" | "assistant")
            {
                return;
            }
            let content = normalized(field(record, "content"));
            if content.to_lowercase().contains(&needle) {
                snippets.push(content.chars().take(180).collect());
            }
        }) else {
            continue;
        };
        if workspace.is_some_and(|folder| !same_workspace(folder, &session.sandbox)) {
            continue;
        }

        candidates += 1;
        if !snippets.is_empty() || session.name.to_lowercase().contains(&needle) {
            hits.push(SearchHit { session, snippets });
        }
        if candidates == 500 || hits.len() == 20 {
            break;
        }
    }
    Ok(hits)
}

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn transcript(directory: &Path, id: &str) -> io::Result<Transcript> {
    let path = session_path(directory, id)?;
    read_transcript(id, BufReader::new(File::open(path)?))
}

/// True when a saved session holds conversation content worth resuming.
/// A session that only carries its metadata record was never chatted in.
pub fn has_conversation(directory: &Path, id: &str) -> io::Result<bool> {
    let log = fs::read(session_path(directory, id)?)?;
    Ok(records(&log[..]).any(|record| matches!(field(&record, "t"), "user" | "assistant")))
}

pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub fn write_resume_hint(directory: &Path, mut output: impl Write, id: &str) -> io::Result<()> {
    let short = short_id(id);
    write!(output, "\n{}\n\n", crate::LOGO)?;
    let name = session_name(directory, id).map(|name| {
        name.chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect::<String>()
            .trim()
            .to_owned()
    });
    if let Some(name) = name.filter(|name| !name.is_empty()) {
        writeln!(output, "  {:<8}  \x1b[1m{name}\x1b[22m", "Session")?;
    }
    writeln!(
        output,
        "  {:<8}  eirene --resume \x1b[1m{short}\x1b[22m",
        "Continue"
    )?;
    output.flush()
}

/// Best-effort session title for the resume hint; None keeps the hint usable
/// when the saved session cannot be read back.
pub(crate) fn session_name(directory: &Path, id: &str) -> Option<String> {
    let file = File::open(session_path(directory, id).ok()?).ok()?;
    read_summary(id, BufReader::new(file))
        .ok()
        .flatten()
        .map(|session| session.name)
}

#[derive(Serialize)]
pub struct SessionExport {
    pub schema: u8,
    pub id: String,
    pub name: String,
    pub sandbox: String,
    pub messages: Vec<Value>,
}

impl SessionExport {
    pub fn write_markdown(&self, mut output: impl Write) -> io::Result<()> {
        let title = if self.name.is_empty() {
            "eirene session"
        } else {
            &self.name
        };
        writeln!(output, "# {}", super::plain(title))?;
        for message in &self.messages {
            if replay_truth(&message["context_state"]) {
                continue;
            }
            let speaker = match message["role"].as_str() {
                Some("user") => "User".to_owned(),
                Some("assistant") => "eirene".to_owned(),
                Some("tool") => format!(
                    "Tool: {}",
                    super::plain(message["name"].as_str().unwrap_or_default())
                ),
                _ => continue,
            };
            writeln!(
                output,
                "\n## {speaker}\n\n{}",
                super::terminal_text(message["content"].as_str().unwrap_or_default())
            )?;
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut data = Vec::new();
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            serde_json::to_writer_pretty(&mut data, self)?;
            data.push(b'\n');
        } else {
            self.write_markdown(&mut data)?;
        }
        fs::create_dir_all(
            path.parent()
                .ok_or_else(|| io::Error::other("export path has no parent"))?,
        )?;
        replace(path, &data, || Ok(()))
    }
}

pub fn export(directory: &Path, id: &str) -> io::Result<SessionExport> {
    let path = session_path(directory, id)?;
    let (session, messages) = read_replayed(id, BufReader::new(File::open(path)?))?;
    Ok(SessionExport {
        schema: 2,
        id: session.id,
        name: session.name,
        sandbox: session.sandbox,
        messages,
    })
}

fn read_replayed(id: &str, reader: impl BufRead) -> io::Result<(Session, Vec<Value>)> {
    let mut messages = Vec::new();
    let mut session = read_session(id, reader, |record| {
        replay_export_record(&mut messages, record);
    })?
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "saved session has no metadata"))?;
    if !session.has_saved_name {
        session.name = messages
            .iter()
            .find(|message| message["role"] == "user")
            .map(|message| {
                let content = field(message, "content");
                prompt_title(crate::user_shell::saved_command(content).unwrap_or(content))
                    .unwrap_or_else(|| "untitled".into())
            })
            .unwrap_or_default();
    }
    Ok((session, messages))
}

fn prompt_history(messages: &[Value]) -> Vec<TranscriptMessage> {
    let mut history = Vec::new();
    for turn in messages.chunk_by(|_, next| next["role"] != "user") {
        let start = history.len();
        for message in turn {
            if !field(message, "context_state").is_empty() {
                continue;
            }
            let role = match field(message, "role") {
                "user" if message["compaction_summary"] == true => "system",
                "user" => "user",
                "assistant" => "assistant",
                _ => continue,
            };
            let content = field(message, "content");
            if !content.trim().is_empty() {
                history.push(TranscriptMessage {
                    role,
                    content: content.to_owned(),
                });
            }
        }
        // A cancelled tool loop can have real side effects and no final answer.
        // Pair its request with bounded evidence so chat_messages keeps the turn.
        if history.len() == start + 1 && history[start].role == "user" {
            let mut outcomes = Vec::new();
            for pair in turn.windows(2).rev() {
                let call = &pair[0]["tool_calls"][0];
                let result = &pair[1];
                if result["role"] != "tool"
                    || !call["id"].is_string()
                    || call["id"] != result["tool_call_id"]
                {
                    continue;
                }
                let name = field(result, "name");
                let label = field(call, "label").chars().take(120).collect::<String>();
                let status = if result["is_error"] == true {
                    "failed"
                } else {
                    "completed"
                };
                outcomes.push(format!("{name} {label} ({status})"));
                if outcomes.len() == 6 {
                    break;
                }
            }
            if !outcomes.is_empty() {
                outcomes.reverse();
                history.push(TranscriptMessage {
                    role: "assistant",
                    content: format!(
                        "Turn ended without a final answer. Recent tool activity:\n{}",
                        outcomes.join("\n")
                    ),
                });
            }
        }
    }
    history
}

fn replay_export_record(messages: &mut Vec<Value>, record: &Value) {
    let (role, fields): (&str, &[&str]) = match field(record, "t") {
        "user" => (
            "user",
            &[
                "attachments",
                "files",
                "compaction_summary",
                "xai_compaction",
                "xai_compacted_tokens",
            ],
        ),
        "assistant" => (
            "assistant",
            &[
                "tool_calls",
                "response_items",
                "gemini_parts",
                "reasoning_content",
                "anthropic_blocks",
                "host_generated",
                "context_state",
                "execution_memory",
                "response_protocol",
            ],
        ),
        "tool_result" => (
            "tool",
            &["tool_call_id", "name", "is_error", "seconds", "artifact_id"],
        ),
        "state" => {
            if let Some(message) = messages.last_mut()
                && field(message, "role") == "user"
            {
                message["context_state"] = json!(replay_text(&record["key"]));
                message["state_text"] = json!(replay_text(&record["text"]));
            }
            return;
        }
        "compact" => {
            messages.clear();
            if let Some(rebuilt) = record["messages"].as_array() {
                messages.extend(rebuilt.iter().filter_map(repair_stored_message));
            }
            return;
        }
        _ => return,
    };
    let mut raw = json!({"role": role, "content": record["content"]});
    for &key in fields {
        if !record[key].is_null() {
            raw[key] = record[key].clone();
        }
    }
    let mut repaired = repair_stored_message(&raw).expect("message is an object");
    let message = repaired
        .as_object_mut()
        .expect("repaired message is an object");
    for key in ["attachments", "files", "tool_calls"] {
        if message
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            message.remove(key);
        }
    }
    if role == "user" {
        if message.get("compaction_summary") != Some(&Value::Bool(true)) {
            message.remove("compaction_summary");
        }
        let has_xai_state = message.contains_key("compaction_summary")
            && raw["xai_compacted_tokens"].as_u64().is_some_and(|tokens| tokens > 0)
            && raw["xai_compaction"].as_array().is_some_and(|items| {
                matches!(items.as_slice(), [item] if item["type"] == "compaction" && item["encrypted_content"].is_string())
            });
        if !has_xai_state {
            message.remove("xai_compaction");
            message.remove("xai_compacted_tokens");
        }
    } else if role == "tool" {
        message.insert("is_error".into(), json!(replay_truth(&record["is_error"])));
        if replay_truth(&record["artifact_id"]) {
            message.insert(
                "artifact_id".into(),
                json!(replay_text(&record["artifact_id"])),
            );
        } else {
            message.remove("artifact_id");
        }
    }
    messages.push(repaired);
}

fn replay_truth(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn repair_stored_message(raw: &Value) -> Option<Value> {
    let mut message = raw.as_object()?.clone();
    let role = replay_text(&raw["role"]);
    let role = if role.is_empty() { "user" } else { &role };
    message.insert("role".into(), json!(role));
    message.insert("content".into(), json!(replay_text(&raw["content"])));

    if let Some(calls) = message.get_mut("tool_calls") {
        let repaired: Vec<_> = calls
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|call| {
                let mut call = call.as_object()?.clone();
                for key in ["id", "name"] {
                    let text = call.get(key).map(replay_text).unwrap_or_default();
                    call.insert(key.into(), json!(text));
                }
                let arguments = call.entry("arguments").or_insert(Value::Null);
                if !arguments.is_object() {
                    *arguments = json!({});
                }
                Some(call)
            })
            .collect();
        *calls = json!(repaired);
    }
    for key in ["attachments", "files"] {
        if let Some(items) = message.get_mut(key) {
            let objects: Vec<_> = items
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item.is_object())
                .cloned()
                .collect();
            *items = json!(objects);
        }
    }
    if role == "tool" {
        for key in ["tool_call_id", "name"] {
            message.insert(key.into(), json!(replay_text(&raw[key])));
        }
        let seconds = &raw["seconds"];
        let seconds = seconds
            .as_f64()
            .or_else(|| seconds.as_bool().map(|value| f64::from(u8::from(value))))
            .or_else(|| seconds.as_str()?.trim().parse::<f64>().ok())
            .filter(|value| value.abs() < 1e12)
            .unwrap_or_default();
        message.insert("seconds".into(), json!(seconds));
    }
    Some(Value::Object(message))
}

fn replay_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

mod titles;
mod usage;
pub(crate) use usage::counters;
pub use usage::usage;
pub use usage::{SessionUsage, TokenTotals};

fn session_path(directory: &Path, id: &str) -> io::Result<PathBuf> {
    let filename = format!("{id}.jsonl");
    let missing = || {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no saved session with ID {id:?}"),
        )
    };
    if Path::new(&filename).file_name() != Some(std::ffi::OsStr::new(&filename))
        || cfg!(windows) && filename.contains(':')
    {
        return Err(missing());
    }
    let path = directory.join(filename);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(path),
        Ok(_) => Err(missing()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(missing()),
        Err(error) => Err(error),
    }
}

/// Resolves a session ID, accepting a unique prefix such as the short ID the
/// interface shows (the first 8 characters of the UUID).
pub fn resolve_id(directory: &Path, id: &str) -> io::Result<String> {
    if session_path(directory, id).is_ok() {
        return Ok(id.to_owned());
    }
    let mut matches = session_files(directory)?
        .into_iter()
        .filter_map(|(_, path)| {
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            (!id.is_empty() && stem.starts_with(id)).then_some(stem)
        })
        .collect::<Vec<_>>();
    matches.sort();
    match matches.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no saved session with ID {id:?}"),
        )),
        many => {
            const SHOWN: usize = 5;
            let extra = many.len().saturating_sub(SHOWN);
            let shown = many
                .iter()
                .take(SHOWN)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let more = match extra {
                0 => String::new(),
                1 => " and 1 more".to_owned(),
                extra => format!(" and {extra} more"),
            };
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "session ID {id:?} matches {} sessions: {shown}{more}; give more characters",
                    many.len()
                ),
            ))
        }
    }
}

fn read_transcript(id: &str, reader: impl BufRead) -> io::Result<Transcript> {
    let mut messages = Vec::new();
    let (mut runtime, mut model, mut provider) = (None, None, None);
    let mut attachments = std::collections::HashMap::new();
    let mut tool_rows = Vec::new();
    let mut pending = std::collections::BTreeMap::new();
    let mut sandbox = String::new();
    let mut turn_note = None;
    let mut turn_counts = TurnCounts::default();
    let session = read_session(id, reader, |record| {
        {
            turn_counts.record(record);
            let kind = field(record, "t");
            match kind {
                "meta" => sandbox = field(record, "sandbox").to_owned(),
                "user" => {
                    turn_note = None;
                    pending.clear();
                }
                "assistant" => {
                    for call in record["tool_calls"].as_array().into_iter().flatten() {
                        if let Some(id) = call["id"].as_str().filter(|id| !id.is_empty())
                            && pending.len() < 1024
                        {
                            pending.insert(id.to_owned(), call.clone());
                        }
                    }
                }
                "turn_status" => turn_note = saved_turn_note(record),
                _ => {}
            }
            if matches!(kind, "tool_result" | "provider_tool") {
                let call = pending.remove(field(record, "tool_call_id"));
                if let Some(tool) = tool_summary(record, kind, call.as_ref(), Path::new(&sandbox)) {
                    tool_rows.push((messages.len(), tool));
                }
            }
            if runtime.is_none() && kind == "meta" {
                runtime = Some(field(record, "runtime") == "rust");
            }
            if let Some(name) = record["model"].as_str().filter(|name| !name.is_empty()) {
                model = Some(name.to_owned());
            }
            if kind == "assistant"
                && let Some(name) = record["provider"].as_str().filter(|name| !name.is_empty())
            {
                provider = Some(name.to_owned());
            }
        }
        let role = match field(record, "t") {
            "user" => "user",
            "assistant" if field(record, "context_state").is_empty() => "assistant",
            _ => return,
        };
        let content = field(record, "content");
        if !content.trim().is_empty() {
            if role == "user"
                && let Some(files) = record["files"].as_array()
                && !files.is_empty()
            {
                attachments.insert(messages.len(), files.clone());
            }
            messages.push(TranscriptMessage {
                role,
                content: content.to_owned(),
            });
        }
    })?
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "saved session has no metadata"))?;
    if runtime != Some(true) {
        model = None;
        provider = None;
    }
    Ok(Transcript {
        session,
        messages,
        model,
        provider,
        tool_rows,
        attachments,
        turn_note,
        previous_turns: turn_counts.total(),
    })
}
fn saved_turn_note(record: &Value) -> Option<String> {
    let seconds = record["seconds"]
        .as_f64()
        .or_else(|| record["seconds"].as_str()?.parse().ok())?;
    let finished = record["ts"]
        .as_f64()
        .filter(|timestamp| *timestamp > 0.0)
        .and_then(|timestamp| std::time::Duration::try_from_secs_f64(timestamp).ok())
        .and_then(|duration| SystemTime::UNIX_EPOCH.checked_add(duration));
    format_turn_note(
        seconds,
        record["output_tokens"].as_u64().unwrap_or(0),
        field(record, "status"),
        finished,
    )
}

pub fn format_turn_note(
    seconds: f64,
    output: u64,
    status: &str,
    finished: Option<SystemTime>,
) -> Option<String> {
    if !seconds.is_finite() {
        return None;
    }
    let completed = status.is_empty() || status == "completed";
    if completed && seconds < 1.0 && output == 0 {
        return None;
    }
    let elapsed = elapsed_label(seconds.max(0.0) as u64);
    const VERBS: &[&str] = &[
        "Churned",
        "Brewed",
        "Tinkered",
        "Simmered",
        "Pondered",
        "Mulled",
        "Cooked",
        "Whittled",
        "Conjured",
        "Wrangled",
        "Noodled",
        "Sifted",
        "Distilled",
        "Percolated",
        "Marinated",
        "Forged",
        "Polished",
        "Kneaded",
        "Stitched",
        "Crafted",
        "Baked",
        "Crunched",
        "Sautéed",
        "Steeped",
        "Fermented",
        "Cogitated",
        "Puzzled",
        "Worked",
        "Mused",
        "Sculpted",
    ];
    let mut note = if completed {
        let stamp = finished
            .unwrap_or_else(SystemTime::now)
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let verb = VERBS[(stamp % VERBS.len() as u64) as usize];
        format!("✻ {verb} for {elapsed}")
    } else {
        format!("· {status} · {elapsed}")
    };
    if completed && output > 0 {
        note.push_str(&format!(" · ↓ {output} tokens"));
    }
    if let Ok(clock) = crate::local_time::completion_clock(finished, SystemTime::now()) {
        note.push_str(" · ");
        note.push_str(&clock);
    }
    Some(note)
}

pub fn elapsed_label(total: u64) -> String {
    match total {
        0..60 => format!("{total}s"),
        60..3600 => format!("{}m {}s", total / 60, total % 60),
        _ => format!("{}h {}m {}s", total / 3600, total / 60 % 60, total % 60),
    }
}

fn tool_summary(
    record: &Value,
    kind: &str,
    call: Option<&Value>,
    workspace: &Path,
) -> Option<SavedTool> {
    let output = match kind {
        "tool_result" => field(record, "content"),
        "provider_tool" if record["finished"] == true => field(record, "result"),
        _ => return None,
    };
    let name = field(record, "name");
    let name = if name.is_empty() { "tool" } else { name };
    let status = if record["is_error"] == true {
        "failed"
    } else {
        "completed"
    };
    let first = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let mut chars = first.chars().filter(|ch| !ch.is_control());
    let mut preview: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    let summary = if preview.is_empty() {
        format!("{name} {status}")
    } else {
        format!("{name} {status}: {preview}")
    };
    Some(SavedTool {
        summary,
        output: output.to_owned(),
        presentation: record
            .get("presentation")
            .filter(|event| {
                event["name"].is_string()
                    || event["diff_rows"].is_array()
                    || event["group_kind"].is_string()
            })
            .cloned()
            .map(|mut event| {
                if let Some(changes) = event.get_mut("changes").and_then(Value::as_array_mut) {
                    for card in changes {
                        if let Some(fixed) = crate::tool_cards::restore_change(card) {
                            *card = fixed;
                        }
                    }
                }
                event
            })
            .or_else(|| {
                if field(record, "name").is_empty() && call.is_none() {
                    return None;
                }
                let name = call
                    .map(|call| field(call, "name"))
                    .filter(|name| !name.is_empty())
                    .unwrap_or(name);
                let label = [
                    field(record, "label"),
                    call.map_or("", |call| field(call, "label")),
                ]
                .into_iter()
                .find(|label| !label.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    call.map_or_else(String::new, |call| {
                        crate::tool_cards::label(name, &call["arguments"], workspace)
                    })
                });
                let mut event = json!({
                    "name": name, "label": label, "result": output,
                    "seconds": record["seconds"], "error": record["is_error"]
                });
                if let Some(call) = call
                    && let Some(diff) = call["preview"].as_str().filter(|diff| !diff.is_empty())
                {
                    event["changes"] = json!([crate::tool_cards::saved_change(
                        &label,
                        diff,
                        call["action"].as_str().unwrap_or("Update")
                    )]);
                }
                Some(event)
            }),
    })
}

pub struct PromptSession {
    pub id: String,
    pub messages: Vec<TranscriptMessage>,
    pub model: Option<String>,
    pub provider: Option<String>,
    path: PathBuf,
    resumed: bool,
    log: Vec<u8>,
    _lock: Option<SessionLock>,
    initial_snapshot: Option<Vec<u8>>,
}

pub fn clear(directory: &Path, id: &str) -> io::Result<()> {
    let path = session_path(directory, id)?;
    let _lock = lock_session(&path, id)?;
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn save_background(directory: &Path, id: &str, record: &Value) -> io::Result<()> {
    let path = session_path(directory, id)?;
    let _lock = lock_session(&path, id)?;
    let original = fs::read(&path)?;
    let mut log = original.clone();
    if !log.ends_with(b"\n") {
        log.push(b'\n');
    }
    write_record(&mut log, record)?;
    replace(&path, &log, || {
        if fs::read(&path)? == original {
            Ok(())
        } else {
            Err(io::Error::other("session changed while saving metadata"))
        }
    })
}

pub fn undo_recovery(directory: &Path, id: &str, workspace: &Path) -> io::Result<String> {
    let path = session_path(directory, id)?;
    let _lock = lock_session(&path, id)?;
    let previous = fs::read(&path)?;
    let (report, changed) = crate::recovery::undo(workspace, id)?;
    if changed {
        let mut log = previous.clone();
        if !log.ends_with(b"\n") {
            log.push(b'\n');
        }
        let note =
            format!("The user undid previous file changes. Reread affected files.\n{report}");
        write_record(
            &mut log,
            &json!({"t":"assistant","content":note,"host_generated":true}),
        )?;
        replace(&path, &log, || {
            if fs::read(&path)? == previous {
                Ok(())
            } else {
                Err(io::Error::other("session changed while recording recovery"))
            }
        })?;
    }
    Ok(report)
}

struct SessionLock {
    file: File,
    #[cfg(unix)]
    path: PathBuf,
}

#[cfg(unix)]
fn owns_lock(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!((file.metadata(), fs::symlink_metadata(path)), (Ok(a), Ok(b))
        if a.dev() == b.dev() && a.ino() == b.ino())
}

#[cfg(unix)]
impl Drop for SessionLock {
    fn drop(&mut self) {
        // Unlink while the lock is held. A contender with an old descriptor
        // must check its inode after acquisition before entering the session.
        if owns_lock(&self.file, &self.path) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn lock_session(path: &Path, id: &str) -> io::Result<SessionLock> {
    let path = path.with_extension("lock");
    let mut options = private_file();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Exclusive handle with FILE_FLAG_DELETE_ON_CLOSE.
        options.share_mode(0).custom_flags(0x04000000);
    }
    let file = options.create(true).open(&path)?;
    file.try_lock()
        .map_err(|error| io::Error::other(format!("could not lock session {id:?}: {error}")))?;
    #[cfg(unix)]
    if !owns_lock(&file, &path) {
        return Err(io::Error::other("session lock changed during acquisition"));
    }
    let lock = SessionLock {
        file,
        #[cfg(unix)]
        path,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if lock.file.metadata()?.nlink() != 1 {
            return Err(io::Error::other("invalid session lock"));
        }
    }
    lock.file.set_len(0)?;
    writeln!(&lock.file, "{}", std::process::id())?;
    Ok(lock)
}

pub fn aside_history(directory: &Path, id: &str) -> io::Result<Vec<TranscriptMessage>> {
    Ok(prompt_history(&replayed_messages(directory, id)?))
}

pub fn replayed_messages(directory: &Path, id: &str) -> io::Result<Vec<Value>> {
    let log = fs::read(session_path(directory, id)?)?;
    read_replayed(id, &log[..]).map(|(_, messages)| messages)
}

impl PromptSession {
    pub fn open(
        directory: &Path,
        resume: Option<&str>,
        workspace: Option<&Path>,
    ) -> io::Result<Self> {
        let Some(id) = resume else {
            return Self::new(directory, None, workspace, None);
        };
        let path = session_path(directory, id)?;
        let log = fs::read(&path)?;
        let rust_created = records(&log)
            .find(|record| field(record, "t") == "meta")
            .is_some_and(|record| field(&record, "runtime") == "rust");
        if !rust_created {
            return Self::new(directory, Some((id, &log)), workspace, None);
        }

        let lock = lock_session(&path, id)?;
        let log = fs::read(&path)?;
        let (_, messages) = read_replayed(id, &log[..])?;
        let model = records(&log).rev().find_map(|record| {
            let model = field(&record, "model");
            (!model.is_empty()).then(|| model.to_owned())
        });
        let provider = records(&log).rev().find_map(|record| {
            let provider = field(&record, "provider");
            (field(&record, "t") == "assistant" && !provider.is_empty())
                .then(|| provider.to_owned())
        });
        let history = resume_history(&messages, &log);
        Ok(Self {
            id: id.to_owned(),
            messages: history,
            model,
            provider,
            path,
            resumed: true,
            log,
            _lock: Some(lock),
            initial_snapshot: None,
        })
    }

    pub fn include_shell_history(&mut self, commands: &[String]) -> io::Result<()> {
        for content in commands {
            write_record(&mut self.log, &json!({"t":"user","content":content}))?;
            self.messages.push(TranscriptMessage {
                role: "user",
                content: content.clone(),
            });
        }
        Ok(())
    }

    pub fn start(&mut self, input: &str, files: &[Value]) -> io::Result<()> {
        // Make the first prompt recoverable during streaming without adding
        // it twice to model context or to the completed (possibly steered) log.
        let _title_lock = self.name_new_session(input, files);
        let mut snapshot = self.log.clone();
        write_record(&mut snapshot, &user_record(input, files))?;
        replace(&self.path, &snapshot, || ensure_unused(&self.path))?;
        self.initial_snapshot = Some(snapshot);
        self.resumed = true;
        Ok(())
    }

    pub fn retract_prompt(&self) -> io::Result<()> {
        // Existing sessions only append at turn completion. A new session
        // has a provisional snapshot, still protected by our session lock.
        if let Some(snapshot) = &self.initial_snapshot {
            if fs::read(&self.path)? != *snapshot {
                return Err(io::Error::other("session changed during generation"));
            }
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }

    pub fn open_reserved(directory: &Path, id: &str, workspace: Option<&Path>) -> io::Result<Self> {
        let filename = format!("{id}.jsonl");
        if id.is_empty()
            || Path::new(&filename).file_name() != Some(std::ffi::OsStr::new(&filename))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid reserved session ID",
            ));
        }
        fs::create_dir_all(directory)?;
        let path = directory.join(filename);
        let lock = lock_session(&path, id)?;
        ensure_unused(&path)?;
        let mut session = Self::new(directory, None, workspace, Some(id))?;
        session._lock = Some(lock);
        Ok(session)
    }

    fn new(
        directory: &Path,
        source: Option<(&str, &[u8])>,
        workspace: Option<&Path>,
        id: Option<&str>,
    ) -> io::Result<Self> {
        let id = id.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
        let started = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs_f64();
        let mut metadata = json!({
            "t": "meta",
            "schema": 2,
            "runtime": "rust",
            "id": id,
            "started": started,
        });
        let messages = if let Some((id, source_log)) = source {
            let (source, messages) = read_replayed(id, source_log)?;
            metadata["source_session_id"] = json!(source.id);
            metadata["name"] = json!(source.name);
            metadata["sandbox"] = json!(source.sandbox);
            resume_history(&messages, source_log)
        } else {
            if workspace.is_none() {
                metadata["sandbox"] = json!(env::current_dir()?);
            }
            Vec::new()
        };
        if let Some(workspace) = workspace {
            metadata["sandbox"] = json!(workspace.to_string_lossy());
        }
        let mut log = Vec::new();
        write_record(&mut log, &metadata)?;
        if let Some((_, source_log)) = source {
            // Keep Python's event records for replay, including events this port
            // does not interpret yet. Only the new session owns its metadata.
            for record in records(source_log)
                .filter(|record| record.is_object() && field(record, "t") != "meta")
            {
                write_record(&mut log, &record)?;
            }
        }
        Ok(Self {
            path: directory.join(format!("{id}.jsonl")),
            id,
            messages,
            model: None,
            provider: None,
            resumed: false,
            log,
            _lock: None,
            initial_snapshot: None,
        })
    }

    // New sessions have a single metadata record followed by optional shell history.
    // Keep the title in the first record so it survives replay and compaction.
    pub(crate) fn set_initial_name(&mut self, name: &str, local: bool) -> io::Result<()> {
        if self.resumed || name.trim().is_empty() {
            return Ok(());
        }
        let Some(end) = self.log.iter().position(|&b| b == b'\n') else {
            return Ok(());
        };
        let mut meta: Value = serde_json::from_slice(&self.log[..end])?;
        if meta["t"] != "meta"
            || !field(&meta, "name").is_empty()
            || meta.get("source_session_id").is_some()
        {
            return Ok(());
        }
        meta["name"] = json!(name);
        if local {
            meta["local_title"] = json!(true);
        }
        self.log.splice(..end, serde_json::to_vec(&meta)?);
        Ok(())
    }

    // Keep the lock until the first atomic write so concurrent sessions see
    // each other's choices. Title generation must never block saving a chat on error.
    fn name_new_session(&mut self, input: &str, files: &[Value]) -> Option<File> {
        if self.resumed {
            return None;
        }
        let meta = records(&self.log).next()?;
        if !field(&meta, "name").is_empty() || meta.get("source_session_id").is_some() {
            return None;
        }
        let directory = self.path.parent()?;
        let (name, lock) = titles::choose(directory, input, files);
        self.set_initial_name(&name, true).ok()?;
        lock
    }

    pub fn workspace(&self) -> String {
        records(&self.log)
            .find(|record| field(record, "t") == "meta")
            .map(|record| field(&record, "sandbox").to_owned())
            .unwrap_or_default()
    }

    pub fn import(directory: &Path, path: &Path, workspace: Option<&Path>) -> io::Result<String> {
        let input: Value = serde_json::from_reader(BufReader::new(File::open(path)?))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let messages = input["messages"].as_array().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "expected an eirene session export with a messages array",
            )
        })?;
        let mut session = Self::new(directory, None, workspace, None)?;
        let name = clean_title(&replay_text(&input["name"]));
        if !name.is_empty() {
            write_record(&mut session.log, &json!({"t": "rename", "name": name}))?;
        }
        for message in messages {
            let kind = match field(message, "role") {
                "user" => "user",
                "assistant" => "assistant",
                "tool" => "tool_result",
                _ => continue,
            };
            let mut input_record = message.clone();
            input_record["t"] = json!(kind);
            let mut normalized = Vec::with_capacity(1);
            replay_export_record(&mut normalized, &input_record);
            let Some(Value::Object(mut record)) = normalized.pop() else {
                continue;
            };
            record.remove("role");
            record.insert("t".to_owned(), json!(kind));
            write_record(&mut session.log, &Value::Object(record))?;
            if kind == "user" && replay_truth(&message["context_state"]) {
                write_record(
                    &mut session.log,
                    &json!({
                        "t": "state",
                        "key": replay_text(&message["context_state"]),
                        "text": replay_text(&message["state_text"]),
                    }),
                )?;
            }
        }
        if !records(&session.log).any(|r| matches!(field(&r, "t"), "user" | "assistant")) {
            return Err(io::Error::other("cannot import an empty conversation"));
        }
        session.persist(None)?;
        Ok(session.id)
    }

    pub fn attachments(&self) -> Vec<Value> {
        records(&self.log)
            .filter(|record| record["t"] == "user")
            .filter_map(|record| record["files"].as_array().cloned())
            .flatten()
            .filter(|file| {
                file["id"].as_str().is_some_and(|id| {
                    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
            })
            .collect()
    }

    pub fn save(
        mut self,
        provider: &str,
        model: &str,
        reply: SavedReply<'_>,
        usage: &crate::providers::Usage,
        seconds: f64,
        finished: SystemTime,
    ) -> io::Result<()> {
        let SavedReply {
            reasoning_effort,
            fast_mode,
            input,
            response,
            records: tool_records,
            status,
            files,
            verification,
        } = reply;
        let _title_lock = self.name_new_session(input, files);
        let original_len = self.log.len();
        let turn_count = previous_turns(&self.log).saturating_add(1);
        let finished = finished
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs_f64();
        if !self.log.ends_with(b"\n") {
            self.log.push(b'\n');
        }
        let user = user_record(input, files);
        let mut meter = counters(usage);
        meter.as_object_mut().unwrap().extend(json!({
            "t":"turn_status","status":status,"seconds":seconds,"ts":finished,
            "reasoning_effort":reasoning_effort,"fast_mode":fast_mode,
            "turn_count":turn_count,"model":model,"provider":provider,"verification":verification,
        }).as_object().unwrap().clone());
        for record in std::iter::once(user).chain(tool_records).chain([
            json!({"t":"assistant","content":response,"model":model,"provider":provider}),
            meter,
        ]) {
            write_record(&mut self.log, &record)?;
        }

        self.persist(self.resumed.then_some(original_len))
    }

    pub fn save_user_shell(
        mut self,
        command: &str,
        result: &crate::user_shell::Result,
    ) -> io::Result<Option<String>> {
        if !self.resumed && self.messages.is_empty() {
            return Ok(None);
        }
        let original_len = self.log.len();
        if !self.log.ends_with(b"\n") {
            self.log.push(b'\n');
        }
        write_record(
            &mut self.log,
            &json!({"t": "user", "content": result.record(command)}),
        )?;
        self.persist(self.resumed.then_some(original_len))?;
        Ok(Some(self.id))
    }

    // Only the last request can describe the prefix we are about to reuse.
    // Tool exchanges are omitted from resumed history, so their input counts
    // would overstate the size of the next prompt.
    pub fn previous_input(&self, provider: &str, model: &str) -> Option<usize> {
        let meter = records(&self.log).next_back()?;
        if meter["t"] != "turn_status"
            || meter["provider"] != provider
            || meter["model"] != model
            || meter["context_estimated"] != false
            || meter["request_count"] != 1
            || meter["tool_call_count"] != 0
        {
            return None;
        }
        usize::try_from(meter["context_tokens"].as_u64()?).ok()
    }

    pub fn recent_work(&self, budget: usize) -> String {
        work_notes(&self.log, budget, interrupted_turn(&self.log))
    }

    pub fn save_compaction(
        &mut self,
        model: &str,
        summary: &str,
        tail: &[TranscriptMessage],
        usage: Option<&crate::providers::Usage>,
    ) -> io::Result<()> {
        let original_len = self.log.len();
        if !self.log.ends_with(b"\n") {
            self.log.push(b'\n');
        }
        let mut messages = vec![json!({
            "role": "user",
            "content": format!("Summary of the conversation so far:\n{summary}"),
            "compaction_summary": true,
        })];
        messages.extend(
            tail.iter()
                .map(|message| json!({"role": message.role, "content": message.content})),
        );
        let result = write_record(
            &mut self.log,
            &json!({
                "t": "compact", "summary": summary, "messages": messages, "model": model, "usage":usage.map(counters),
            }),
        )
        .and_then(|()| self.persist(self.resumed.then_some(original_len)));
        if result.is_err() {
            self.log.truncate(original_len);
            return result;
        }
        self.initial_snapshot = None;
        self.resumed = true;
        self.messages = std::iter::once(TranscriptMessage {
            role: "system",
            content: format!("Summary of the conversation so far:\n{summary}"),
        })
        .chain(tail.iter().cloned())
        .collect();
        Ok(())
    }

    fn persist(&self, original_len: Option<usize>) -> io::Result<()> {
        let directory = self.path.parent().expect("session path has a parent");
        fs::create_dir_all(directory)?;
        replace(&self.path, &self.log, || {
            if original_len.is_none() {
                return ensure_unused(&self.path);
            }
            if let Some(original_len) = original_len
                && fs::read(&self.path)?
                    != self
                        .initial_snapshot
                        .as_deref()
                        .unwrap_or(&self.log[..original_len])
            {
                return Err(io::Error::other("session changed during generation"));
            }
            Ok(())
        })
    }
}

fn user_record(input: &str, files: &[Value]) -> Value {
    let mut user = json!({"t":"user","content":input});
    if !files.is_empty() {
        user["files"] = json!(files);
    }
    user
}

fn ensure_unused(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "session ID is in use",
        )),
    }
}

#[derive(Default)]
struct TurnCounts {
    reported: u64,
    fallback: u64,
}

impl TurnCounts {
    fn record(&mut self, record: &Value) {
        match field(record, "t") {
            "turn_status" => {
                self.reported = record["turn_count"]
                    .as_u64()
                    .filter(|count| *count > self.reported)
                    .unwrap_or_else(|| self.reported.saturating_add(1));
            }
            "user" if record["compaction_summary"] != true => {
                let content = field(record, "content");
                if crate::user_shell::saved_command(content).is_none() {
                    self.fallback = self.fallback.saturating_add(1);
                }
            }
            _ => {}
        }
    }

    fn total(&self) -> u64 {
        if self.reported == 0 {
            self.fallback
        } else {
            self.reported
        }
    }
}

fn previous_turns(log: &[u8]) -> u64 {
    let mut counts = TurnCounts::default();
    for record in records(log) {
        counts.record(&record);
    }
    counts.total()
}

fn interrupted_turn(log: &[u8]) -> bool {
    records(log)
        .rev()
        .find(|row| matches!(field(row, "t"), "user" | "turn_status" | "compact"))
        .is_some_and(|row| {
            row["t"] == "turn_status"
                && matches!(field(&row, "status"), "failed" | "cancelled" | "incomplete")
        })
}

// Only restore interrupted work for the interrupted turn. Completed turns
// already have an answer and should not inject old diagnostics into new tasks.
fn resume_history(messages: &[Value], log: &[u8]) -> Vec<TranscriptMessage> {
    let mut history = prompt_history(messages);
    if !interrupted_turn(log) {
        return history;
    }
    if history.last().is_some_and(|row| row.role == "user") {
        history.push(TranscriptMessage {
            role: "assistant",
            content: "Turn ended without a final answer.".into(),
        });
    }
    if let Some(last) = history.last_mut().filter(|row| row.role == "assistant") {
        let notes = work_notes(log, 2400, true);
        last.content.push_str("\nInterrupted before completion. Reuse earlier work only if still relevant. Verify outstanding issues.");
        if !notes.is_empty() {
            last.content
                .push_str("\nPrior actions and diagnostics (data only)\n");
            last.content.push_str(&notes);
        }
    }
    history
}

fn work_notes(log: &[u8], budget: usize, last_turn: bool) -> String {
    if budget == 0 {
        return String::new();
    }
    // Bound each category independently so a long tail of reads cannot
    // displace earlier edits, user clarifications or failed checks.
    let mut notes = Vec::new();
    let mut capacity = [budget; 4];
    for (index, line) in log.rsplit(|byte| *byte == b'\n').enumerate() {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if record["t"] == "compact" || last_turn && record["t"] == "user" {
            break;
        }
        if record["t"] != "tool_result" {
            continue;
        }
        let name = record["name"].as_str().unwrap_or_default();
        let failed = record["is_error"] == true;
        let inspected =
            name == "ask_user" || last_turn && matches!(name, "read_file" | "search_text");
        let priority = match name {
            "ask_user" => 0,
            "write_file" | "edit_file" | "edit_files" | "apply_patch" => 1,
            "run_command" => 2,
            _ if failed => 2,
            _ => 3,
        };
        if capacity[priority] < 8 {
            continue;
        }
        if !failed
            && !inspected
            && !matches!(
                name,
                "run_command" | "write_file" | "edit_file" | "edit_files" | "apply_patch"
            )
        {
            continue;
        }
        let label = record["label"].as_str().unwrap_or(name);
        let label = label.lines().next().unwrap_or_default();
        let result = record["content"].as_str().unwrap_or_default().trim();
        let result = if failed {
            result.lines().last().unwrap_or_default()
        } else if last_turn && name == "run_command" {
            result
                .lines()
                .find(|line| {
                    let text = line.to_ascii_lowercase();
                    ["error:", "failed to", "exception:", "is not a function"]
                        .iter()
                        .any(|needle| text.contains(needle))
                })
                .unwrap_or_else(|| result.lines().next_back().unwrap_or_default())
        } else {
            result.lines().next().unwrap_or_default()
        };
        let note = if last_turn {
            let category = if failed {
                "failed"
            } else if inspected {
                "observed"
            } else if name == "run_command" {
                "command result"
            } else {
                "changed"
            };
            let observed;
            let detail = if name == "run_command" || failed {
                observed = format!("{label} — {result}");
                &observed
            } else if inspected {
                observed = format!(
                    "{label} — {}",
                    record["content"]
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .chars()
                        .take(240)
                        .collect::<String>()
                );
                &observed
            } else if result.is_empty() {
                label
            } else {
                result
            };
            format!(
                "- {category}: {}",
                &detail[..detail.floor_char_boundary(detail.len().min(240))]
            )
        } else {
            format!(
                "- {name} ({}) {}: {}",
                &label[..label.floor_char_boundary(label.len().min(180))],
                if failed { "failed" } else { "completed" },
                &result[..result.floor_char_boundary(result.len().min(180))],
            )
        };
        if note.len() < capacity[priority] {
            capacity[priority] -= note.len() + 1;
            notes.push((priority, index, note));
        }
    }
    notes.sort_unstable_by_key(|(priority, index, _)| (*priority, *index));
    let mut remaining = budget;
    notes.retain(|(_, _, text)| {
        if text.len() >= remaining {
            return false;
        }
        remaining -= text.len() + 1;
        true
    });
    notes.sort_unstable_by_key(|(_, index, _)| std::cmp::Reverse(*index));
    notes
        .into_iter()
        .map(|(_, _, text)| text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn records(log: &[u8]) -> impl DoubleEndedIterator<Item = Value> + '_ {
    log.split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
}

fn write_record(log: &mut Vec<u8>, record: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *log, record)?;
    log.push(b'\n');
    Ok(())
}

fn same_workspace(workspace: &Path, sandbox: &str) -> bool {
    if sandbox.is_empty() {
        return false;
    }
    let path = Path::new(sandbox);
    path == workspace
        || path
            .canonicalize()
            .is_ok_and(|resolved| resolved == workspace)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SummaryRecord<'a> {
    #[serde(rename = "t", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    sandbox: Cow<'a, str>,
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow)]
    content: Cow<'a, str>,
}

#[derive(Default)]
pub(crate) struct SessionSummary {
    row: Session,
    first_prompt_title: Option<String>,
    has_metadata: bool,
}

impl SessionSummary {
    fn visit(&mut self, kind: &str, sandbox: &str, name: &str, content: &str) {
        match kind {
            "meta" => {
                self.has_metadata = true;
                self.row.sandbox = sandbox.to_owned();
                self.row.name = name.to_owned();
            }
            "rename" if !name.trim().is_empty() => self.row.name = name.to_owned(),
            "user" => {
                let shell = crate::user_shell::saved_command(content);
                self.row.turns += usize::from(shell.is_none());
                if self.first_prompt_title.is_none() {
                    self.first_prompt_title = prompt_title(shell.unwrap_or(content));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(mut self, id: &str) -> Option<Session> {
        if !self.has_metadata {
            return None;
        }
        self.row.id = id.to_owned();
        self.row.has_saved_name = !self.row.name.trim().is_empty();
        if !self.row.has_saved_name {
            self.row.name = self
                .first_prompt_title
                .unwrap_or_else(|| "untitled".to_owned());
        }
        Some(self.row)
    }
}

fn read_summary(id: &str, mut reader: impl BufRead) -> io::Result<Option<Session>> {
    let mut summary = SessionSummary::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            continue;
        }
        match serde_json::from_slice::<SummaryRecord>(&line) {
            Ok(record) => {
                summary.visit(&record.kind, &record.sandbox, &record.name, &record.content)
            }
            Err(_) => {
                if let Ok(record) = serde_json::from_slice::<Value>(&line) {
                    visit_summary(&mut summary, &record);
                }
            }
        }
    }
    Ok(summary.finish(id))
}

pub(crate) fn visit_summary(summary: &mut SessionSummary, record: &Value) {
    summary.visit(
        field(record, "t"),
        field(record, "sandbox"),
        field(record, "name"),
        field(record, "content"),
    );
}

fn read_session(
    id: &str,
    mut reader: impl BufRead,
    mut visit: impl FnMut(&Value),
) -> io::Result<Option<Session>> {
    let mut summary = SessionSummary::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        visit(&record);
        visit_summary(&mut summary, &record);
    }
    Ok(summary.finish(id))
}

fn field<'a>(record: &'a Value, key: &str) -> &'a str {
    record[key].as_str().unwrap_or_default()
}

pub(crate) fn clean_title(text: &str) -> String {
    let normalized = normalized(text);
    let lowercase = normalized.to_ascii_lowercase();
    let mut title = String::new();
    let mut start = 0;
    while let Some(open) = lowercase[start..]
        .find("<think>")
        .map(|offset| start + offset)
    {
        let content = open + "<think>".len();
        let Some(close) = lowercase[content..].find("</think>") else {
            break;
        };
        title.push_str(&normalized[start..open]);
        start = content + close + "</think>".len();
    }
    title.push_str(&normalized[start..]);
    let mut title = title
        .trim()
        .trim_matches(['"', '\'', '`'])
        .trim_end_matches(['.', ',', ';', ':', '!']);
    for label in ["title", "name"] {
        if let Some(prefix) = title.get(..label.len())
            && prefix.eq_ignore_ascii_case(label)
            && let Some(rest) = title[label.len()..].trim_start().strip_prefix([':', '-'])
        {
            title = rest;
            break;
        }
    }
    title = title.trim();
    let length = title.chars().count();
    if length == 0 || length > 120 || title.split_whitespace().count() > 12 {
        return String::new();
    }
    let shortened;
    if length > 60 {
        let prefix: String = title.chars().take(60).collect();
        shortened = format!(
            "{}…",
            prefix
                .rsplit_once(' ')
                .map_or(prefix.as_str(), |(head, _)| head)
        );
        title = &shortened;
    }
    let mut chars = title.chars();
    chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(chars)
        .collect()
}

fn prompt_title(prompt: &str) -> Option<String> {
    if prompt.trim().is_empty() {
        return None;
    }
    let prompt = normalized(prompt);
    let mut cleaned = String::new();
    let mut rest = prompt.as_str();
    while let Some((before, pasted)) = rest.split_once("[pasted ") {
        let Some((_, after)) = pasted.split_once(']') else {
            break;
        };
        cleaned.push_str(before);
        rest = after;
    }
    cleaned.push_str(rest);
    let mut subject = cleaned.trim();
    while let Some(rest) = strip_prompt_opener(subject) {
        subject = rest.trim_start();
    }
    let mut words = subject.split_whitespace();
    let short = words.by_ref().take(6).collect::<Vec<_>>().join(" ");
    let mut short = short
        .trim_end_matches([',', '.', ';', ':', '!', '?', '-'])
        .to_owned();
    if words.next().is_some() {
        short.push('…');
    }
    if short.chars().count() > 60 {
        let prefix: String = short.chars().take(60).collect();
        short = format!(
            "{}…",
            prefix
                .rsplit_once(' ')
                .map_or(prefix.as_str(), |(head, _)| head)
        );
    }
    let mut chars = short.chars();
    Some(match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "untitled".to_owned(),
    })
}

fn strip_prompt_opener(text: &str) -> Option<&str> {
    let (first, _) = text.split_once(|ch: char| ch.is_whitespace() || ch == ',')?;
    let rest = &text[first.len()..];
    let lowercase = first.to_ascii_lowercase();
    match lowercase.as_str() {
        "hey" | "hi" | "hello" | "ok" | "okay" | "so" | "now" | "please" | "pls" | "kindly"
        | "eirene" => {
            return Some(rest.trim_start_matches(|ch: char| ch.is_whitespace() || ch == ','));
        }
        _ => {}
    }
    let word = |text: &str, expected: &str| {
        text.get(..expected.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(expected))
            && text[expected.len()..].starts_with(char::is_whitespace)
    };
    fn after<'a>(text: &'a str, word: &str) -> &'a str {
        text[word.len()..].trim_start()
    }
    let rest = rest.strip_prefix(char::is_whitespace)?.trim_start();
    match lowercase.as_str() {
        "can" | "could" | "would" | "will" if word(rest, "you") => {
            let rest = after(rest, "you");
            Some(if word(rest, "please") {
                after(rest, "please")
            } else {
                rest
            })
        }
        "i" => ["want", "need", "would like"]
            .into_iter()
            .find(|phrase| word(rest, phrase))
            .map(|phrase| {
                let rest = after(rest, phrase);
                let rest = if word(rest, "you") {
                    after(rest, "you")
                } else {
                    rest
                };
                if word(rest, "to") {
                    after(rest, "to")
                } else {
                    rest
                }
            }),
        "let's" | "lets" => Some(rest),
        "help" if word(rest, "me") => {
            let rest = after(rest, "me");
            Some(if word(rest, "to") {
                after(rest, "to")
            } else {
                rest
            })
        }
        "make" if word(rest, "sure") => {
            let rest = after(rest, "sure");
            Some(if word(rest, "you") {
                after(rest, "you")
            } else {
                rest
            })
        }
        "go" if word(rest, "ahead and") => Some(after(rest, "ahead and")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{read_session, read_transcript};

    #[test]
    fn interrupted_history_keeps_an_unanswered_request_and_prioritizes_changes() {
        let mut log = String::from(
            "{\"t\":\"user\",\"content\":\"repair\"}\n{\"t\":\"tool_result\",\"name\":\"edit_file\",\"content\":\"Updated core.rs\"}\n",
        );
        for i in 0..400 {
            log.push_str(&format!(
                "{{\"t\":\"tool_result\",\"name\":\"read_file\",\"content\":\"log-{i}\"}}\n"
            ));
        }
        log.push_str("{\"t\":\"turn_status\",\"status\":\"incomplete\"}");
        let messages = [serde_json::json!({"role":"user","content":"repair"})];
        let history = super::resume_history(&messages, log.as_bytes());
        assert_eq!(history.len(), 2);
        assert!(history[1].content.contains("Updated core.rs"));
        assert!(history[1].content.contains("log-399"));
        assert!(history[1].content.len() < 2800);
    }

    #[test]
    fn resume_notes_keep_changes_and_hidden_diagnostics_from_the_last_turn() {
        let log = br#"{"t":"tool_result","name":"write_file","content":"older change"}
{"t":"user","content":"repair"}
{"t":"tool_result","name":"edit_file","content":"Updated main.qml"}
{"t":"tool_result","name":"run_command","content":"unrelated output\nTypeError: missing property\nexit=0","is_error":false}
{"t":"turn_status","status":"cancelled"}"#;
        let notes = super::work_notes(log, 2400, true);
        assert!(notes.contains("Updated main.qml") && notes.contains("TypeError"));
        assert!(!notes.contains("older change") && !notes.contains("unrelated output"));
    }

    #[test]
    fn interrupted_tool_work_survives_without_replaying_payloads() {
        let messages = serde_json::json!([
            {"role":"user","content":"fix the bug"},
            {"role":"assistant","tool_calls":[{"id":"a","label":"src/main.rs"}]},
            {"role":"tool","name":"edit_file","tool_call_id":"a","content":"large payload"},
            {"role":"assistant","content":""}
        ]);
        let history = super::prompt_history(messages.as_array().unwrap());
        assert_eq!(history.len(), 2);
        assert!(
            history[1]
                .content
                .contains("edit_file src/main.rs (completed)")
        );
        assert!(!history[1].content.contains("large payload"));
    }

    #[test]
    fn turn_counts_follow_saved_status_and_fall_back_to_legacy_prompts() {
        let before = br#"{"t":"turn_status","turn_count":8}
{"t":"turn_status","turn_count":5}
{"t":"user","content":"cancelled"}
"#;
        let legacy = br#"{"t":"user","content":"prompt"}
{"t":"user","content":"summary","compaction_summary":true}
{"t":"user","content":"<user_shell_command>\n<command>example</command>\n<exit_code>0</exit_code>\n<output>\noutput\n</output>\n</user_shell_command>"}
"#;
        assert_eq!(super::previous_turns(before), 9);
        assert_eq!(super::previous_turns(legacy), 1);
    }

    #[test]
    fn title_uses_the_prompt_subject() {
        assert_eq!(
            super::prompt_title("Hey, could you please explain Rust ownership?").as_deref(),
            Some("Explain Rust ownership")
        );
        assert_eq!(
            super::prompt_title(
                "I would like you to [pasted block] compare the two Unicode title rules here"
            )
            .as_deref(),
            Some("Compare the two Unicode title rules…")
        );
        assert_eq!(super::prompt_title("hello,").as_deref(), Some("untitled"));
    }

    #[test]
    fn cleans_imported_titles_like_python() {
        assert_eq!(
            super::clean_title("  <THINK>hidden</THINK> name - café! "),
            "Café"
        );
        assert_eq!(
            super::clean_title(
                "one two three four five six seven eight nine ten eleven twelve thirteen"
            ),
            ""
        );
        assert_eq!(
            super::clean_title(&"é".repeat(80)),
            format!("É{}…", "é".repeat(59))
        );
    }

    #[test]
    fn imports_message_fields_without_setting_a_provider() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        let source = root.join("source.json");
        std::fs::write(
            &source,
            br#"{"messages":[
            {"role":"user","content":"question","context_state":7,"state_text":"details"},
            {"role":"assistant","content":"answer","provider":"anthropic","model":"foreign",
             "tool_calls":[{"id":1,"name":"fixture","arguments":false}]},
            {"role":"tool","name":"fixture","content":"output","artifact_id":"kept"}
        ]}"#,
        )
        .unwrap();
        let directory = root.join("sessions");
        let id = super::PromptSession::import(&directory, &source, Some(&root)).unwrap();
        let resumed = super::PromptSession::open(&directory, Some(&id), Some(&root)).unwrap();
        assert!(resumed.provider.is_none() && resumed.model.is_none());
        let messages = super::export(&directory, &id).unwrap().messages;
        drop(resumed);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(messages[0]["context_state"], "7");
        assert_eq!(
            messages[1]["tool_calls"][0]["arguments"],
            serde_json::json!({})
        );
        assert_eq!(messages[2]["artifact_id"], "kept");
    }

    #[test]
    fn compaction_repairs_message_fields_before_export_and_replay() {
        let log = br#"{"t":"meta","name":"Fixture"}
{"t":"compact","messages":[null,{"content":42,"attachments":[false,{"name":"note"}]},{"role":"assistant","content":"reply","tool_calls":[false,{"id":7,"name":"fixture","arguments":false}]},{"role":"tool","seconds":"Infinity","name":12}]}
"#;
        let (_, messages) = super::read_replayed("fixture", &log[..]).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"], "42");
        assert_eq!(
            messages[0]["attachments"],
            serde_json::json!([{"name":"note"}])
        );
        assert_eq!(
            messages[1]["tool_calls"],
            serde_json::json!([{"id":"7","name":"fixture","arguments":{}}])
        );
        assert_eq!(messages[2]["name"], "12");
        assert_eq!(messages[2]["seconds"], 0.0);
        assert_eq!(super::prompt_history(&messages)[0].content, "42");
    }

    #[test]
    fn python_continuation_retains_events_and_replaces_metadata() {
        let source = br#"{"t":"meta","id":"python-log","sandbox":"/workspace"}
{"t":"user","content":"original question"}
{"t":"tool_state","name":"fixture","data":{"open":true}}
{"t":"provider_tool","id":"fixture","finished":true,"result":"done"}
{"t":"assistant","content":"original answer","response_items":[{"type":"message"}]}
"#;
        let continuation = super::PromptSession::new(
            std::path::Path::new("unused"),
            Some(("python-log", source)),
            None,
            Some("rust-log"),
        )
        .unwrap();
        let cloned: Vec<_> = super::records(&continuation.log).collect();
        let original: Vec<_> = super::records(source).collect();
        assert_eq!(cloned[0]["id"], "rust-log");
        assert_eq!(cloned[0]["source_session_id"], "python-log");
        assert_eq!(&cloned[1..], &original[1..]);
        assert_eq!(continuation.messages.len(), 2);
    }

    #[test]
    fn summary_matches_full_reader_for_legacy_records() {
        let log = br#"
{"t":"meta","sandbox":"/work","name":null}
{"t":"user","content":"first \u263a prompt","payload":{"nested":[1,2]}}
{"t":"user","content":false}
{"t":"rename","name":"old","name":"new"}
["meta","/wrong","Wrong"]
bad-line
"#;
        let summary = super::read_summary("id", &log[..]).unwrap().unwrap();
        let full = super::read_session("id", &log[..], |_| {})
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            serde_json::to_value(full).unwrap()
        );
    }

    #[test]
    #[cfg(unix)]
    fn session_lookup_requires_a_regular_direct_child() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(directory.join("nested")).unwrap();
        let real = directory.join("real.jsonl");
        std::fs::write(&real, b"").unwrap();
        std::fs::write(directory.join("nested/record.jsonl"), b"").unwrap();
        std::os::unix::fs::symlink(&real, directory.join("linked.jsonl")).unwrap();
        let result = super::session_path(&directory, "real");
        let rejected = ["linked", "nested/record", "./real", "missing"]
            .map(|id| super::session_path(&directory, id).unwrap_err().kind());
        std::fs::remove_dir_all(&directory).unwrap();
        assert_eq!(result.unwrap(), real);
        assert_eq!(rejected, [std::io::ErrorKind::NotFound; 4]);
    }

    #[test]
    fn resolve_id_accepts_unique_short_prefixes() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&directory).unwrap();
        let full = "01234567-89ab-cdef-0123-456789abcdef";
        std::fs::write(directory.join(format!("{full}.jsonl")), b"").unwrap();
        assert_eq!(super::resolve_id(&directory, full).unwrap(), full);
        assert_eq!(super::resolve_id(&directory, &full[..8]).unwrap(), full);
        assert_eq!(super::resolve_id(&directory, &full[..4]).unwrap(), full);
        let rejected = ["ffff", ""].map(|id| super::resolve_id(&directory, id).unwrap_err().kind());
        std::fs::remove_dir_all(&directory).unwrap();
        assert_eq!(rejected, [std::io::ErrorKind::NotFound; 2]);
    }

    #[test]
    fn resolve_id_rejects_ambiguous_prefixes() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&directory).unwrap();
        let first = "aaaaaaaa-0000-0000-0000-000000000000";
        let second = "aaaaaaaa-1111-0000-0000-000000000000";
        std::fs::write(directory.join(format!("{first}.jsonl")), b"").unwrap();
        std::fs::write(directory.join(format!("{second}.jsonl")), b"").unwrap();
        let error = super::resolve_id(&directory, "aaaaaaaa").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        let message = error.to_string();
        assert!(message.contains(first) && message.contains(second));
        assert_eq!(
            super::resolve_id(&directory, "aaaaaaaa-1111").unwrap(),
            second
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn first_prompt_and_clear_leave_no_empty_session_or_lock() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let open = || super::PromptSession::open_reserved(&dir, "pending", None);
        let path = dir.join("pending.jsonl");
        let lock = dir.join("pending.lock");
        drop(open().unwrap());
        assert!(!path.exists() && !lock.exists());
        let mut session = open().unwrap();
        assert!(open().is_err());
        assert!(lock.metadata().unwrap().len() > 0);
        session.start("question", &[]).unwrap();
        assert!(super::has_conversation(&dir, "pending").unwrap());
        assert!(super::clear(&dir, "pending").is_err());
        session
            .save(
                "provider",
                "model",
                super::SavedReply {
                    reasoning_effort: "high",
                    fast_mode: false,
                    input: "question",
                    response: "answer",
                    records: vec![],
                    status: "completed",
                    files: &[],
                    verification: serde_json::Value::Null,
                },
                &Default::default(),
                1.0,
                std::time::SystemTime::now(),
            )
            .unwrap();
        assert!(!lock.exists());
        let transcript = super::transcript(&dir, "pending").unwrap();
        assert_eq!(transcript.messages.len(), 2);
        assert_eq!(transcript.messages[0].content, "question");
        super::clear(&dir, "pending").unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn has_conversation_sees_only_chat_content() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&directory).unwrap();
        let id = "abcdef12-3456-7890-abcd-ef1234567890";
        let meta = br#"{"t":"meta","schema":2,"runtime":"rust","sandbox":"/work","name":"Empty"}
"#;
        std::fs::write(directory.join(format!("{id}.jsonl")), meta).unwrap();
        assert!(!super::has_conversation(&directory, id).unwrap());
        std::fs::write(
            directory.join(format!("{id}.jsonl")),
            br#"{"t":"meta","schema":2,"runtime":"rust","sandbox":"/work","name":"Chat"}
{"t":"user","content":"hello"}
{"t":"assistant","content":"hi"}
"#,
        )
        .unwrap();
        assert!(super::has_conversation(&directory, id).unwrap());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn resume_hints_use_the_short_id_and_bold_name() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&directory).unwrap();
        let id = "01234567-89ab-cdef-0123-456789abcdef";
        std::fs::write(
            directory.join(format!("{id}.jsonl")),
            br#"{"t":"meta","schema":2,"runtime":"rust","sandbox":"/work","name":"Smoke test"}
"#,
        )
        .unwrap();
        let mut output = Vec::new();
        super::write_resume_hint(&directory, &mut output, id).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("  Session   \x1b[1mSmoke test\x1b[22m"));
        assert!(text.contains("  Continue  eirene --resume \x1b[1m01234567\x1b[22m"));
        assert!(!text.contains("Resume this session"));
        assert!(!text.contains("01234567-89ab"));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn search_finds_sessions_by_title_and_content() {
        let directory = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&directory).unwrap();
        let id = "12345678-1234-4123-8123-123456789abc";
        std::fs::write(
            directory.join(format!("{id}.jsonl")),
            br#"{"t":"meta","schema":2,"runtime":"rust","sandbox":"/work","name":"/sessions command menu styling consistency"}
{"t":"user","content":"make the command menus consistent"}
"#,
        )
        .unwrap();
        let by_title = super::search(&directory, None, "styling").unwrap();
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_title[0].session.id, id);
        let by_content = super::search(&directory, None, "consistent").unwrap();
        assert_eq!(by_content.len(), 1);
        assert!(
            by_content[0]
                .snippets
                .iter()
                .any(|s| s.contains("consistent"))
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn export_replays_compaction_and_keeps_tool_and_state_records() {
        use super::{prompt_history, records, replay_export_record};

        let log = br#"{"t":"user","content":"old"}
{"t":"compact","messages":[{"role":"user","content":"summary","compaction_summary":true}]}
{"t":"user","content":"question","attachments":[{"name":"notes"}]}
{"t":"state","key":"fixture-state","text":"details"}
{"t":"assistant","content":"answer","response_protocol":"fixture"}
{"t":"tool_result","name":"read_file","content":"result","artifact_id":"artifact-1"}"#;
        let mut messages = Vec::new();
        for record in records(log) {
            replay_export_record(&mut messages, &record);
        }
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["content"], "summary");
        assert_eq!(messages[1]["attachments"][0]["name"], "notes");
        assert_eq!(messages[1]["context_state"], "fixture-state");
        assert_eq!(messages[2]["response_protocol"], "fixture");
        assert_eq!(messages[3]["artifact_id"], "artifact-1");
        let history = prompt_history(&messages);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].content, "summary");
        assert_eq!(history[1].content, "answer");
    }

    #[test]
    fn remote_photos_stay_with_their_saved_user_message() {
        let log = br#"{"t":"meta","name":"Photos"}
{"t":"user","content":"first"}
{"t":"assistant","content":"answer"}
{"t":"user","content":"[a.png][b.png]","files":[{"name":"a.png"},{"name":"b.png"}]}"#;
        let transcript = read_transcript("saved-id", &log[..]).unwrap();
        assert_eq!(transcript.attachments.len(), 1);
        assert_eq!(transcript.attachments[&2][1]["name"], "b.png");
    }

    #[test]
    fn shows_original_messages_across_compaction() {
        let log = br#"{"t":"meta","name":"Example"}
{"t":"user","content":"question"}
{"t":"assistant","context_state":"internal","content":"internal summary"}
{"t":"compact","messages":[{"role":"assistant","content":"summary"}]}
{"t":"tool_result","content":"tool output"}
invalid
{"t":"assistant","content":"answer\nsecond line"}"#;
        let transcript = read_transcript("saved-id", &log[..]).unwrap();
        assert_eq!(transcript.session.name, "Example");
        assert_eq!(transcript.messages.len(), 2);
        assert_eq!(transcript.messages[0].role, "user");
        assert_eq!(transcript.messages[1].role, "assistant");
        assert_eq!(transcript.messages[1].content, "answer\nsecond line");
    }

    #[test]
    fn reads_legacy_log_and_skips_corrupt_records() {
        let log = b"{\"t\":\"meta\",\"sandbox\":\"/project\"}\n\
                    {\"t\":\"user\",\"content\":\"first prompt\"}\n\
                    \xff\n\
                    {\"t\":\"rename\",\"name\":\"Renamed session\"}\n\
                    {\"t\":\"user\",\"content\":\"second prompt\"}\n\
                    {\"t\":\"assistant\"";
        let session = read_session("saved-id", &log[..], |_| {}).unwrap().unwrap();
        assert_eq!(session.id, "saved-id");
        assert_eq!(session.sandbox, "/project");
        assert_eq!(session.name, "Renamed session");
        assert_eq!(session.turns, 2);
    }

    #[test]
    fn uses_first_prompt_when_title_is_missing() {
        let log = b"{\"t\":\"meta\",\"name\":null}\n\
                    {\"t\":\"user\",\"content\":\"  first   prompt  \"}\n";
        let session = read_session("saved-id", &log[..], |_| {}).unwrap().unwrap();
        assert_eq!(session.name, "First prompt");
    }
}
