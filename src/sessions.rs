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
    #[cfg(unix)]
    #[serde(skip)]
    pub model: Option<String>,
    #[cfg(unix)]
    #[serde(skip)]
    pub provider: Option<String>,
    #[cfg(unix)]
    #[serde(skip)]
    pub tool_rows: Vec<(usize, SavedTool)>,
    #[cfg(unix)]
    #[serde(skip)]
    pub turn_note: Option<String>,
    #[cfg(unix)]
    #[serde(skip)]
    pub previous_turns: u64,
}

#[cfg(unix)]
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

fn session_files(directory: &Path) -> io::Result<Vec<(SystemTime, PathBuf)>> {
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

pub fn write_resume_hint(mut output: impl Write, id: &str) -> io::Result<()> {
    writeln!(
        output,
        "\n{}\n\nResume this session with: eirene --resume {id}",
        crate::LOGO
    )?;
    output.flush()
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
            "Eirene session"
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
                Some("assistant") => "Eirene".to_owned(),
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

    #[cfg(unix)]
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
    messages
        .iter()
        .filter_map(|message| {
            if !field(message, "context_state").is_empty() {
                return None;
            }
            let role = match field(message, "role") {
                "user" if message["compaction_summary"] == true => "system",
                "user" => "user",
                "assistant" => "assistant",
                _ => return None,
            };
            let content = field(message, "content");
            (!content.trim().is_empty()).then(|| TranscriptMessage {
                role,
                content: content.to_owned(),
            })
        })
        .collect()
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

#[derive(Default, Serialize)]
pub struct TokenTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub recorded_turns: usize,
    pub turns_with_input_count: usize,
    pub turns_with_output_count: usize,
}

impl TokenTotals {
    fn add(&mut self, input: Option<u64>, output: Option<u64>, cached: u64) {
        self.input_tokens = self.input_tokens.saturating_add(input.unwrap_or_default());
        self.output_tokens = self
            .output_tokens
            .saturating_add(output.unwrap_or_default());
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(cached.min(input.unwrap_or_default()));
        self.recorded_turns += 1;
        self.turns_with_input_count += usize::from(input.is_some());
        self.turns_with_output_count += usize::from(output.is_some());
    }
}

#[derive(Default, Serialize)]
pub struct SessionUsage {
    pub id: String,
    #[serde(flatten)]
    pub totals: TokenTotals,
    pub by_model: std::collections::BTreeMap<String, TokenTotals>,
    pub cost_usd: Option<f64>,
    #[serde(skip)]
    pub(crate) context_tokens: Option<u64>,
}

impl SessionUsage {
    pub fn record(&mut self, model: &str, input: Option<u64>, output: Option<u64>, cached: u64) {
        self.totals.add(input, output, cached);
        self.by_model
            .entry(model.to_owned())
            .or_default()
            .add(input, output, cached);
    }

    pub fn summary(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Input tokens: {}", self.totals.input_tokens),
            format!("Output tokens: {}", self.totals.output_tokens),
        ];
        let total = self
            .totals
            .input_tokens
            .saturating_add(self.totals.output_tokens);
        lines.push(format!("Total tokens: {total}"));
        if let Some(tokens) = self.context_tokens {
            lines.push(format!("Estimated context: {tokens} tokens"));
        }
        if self.totals.cached_input_tokens > 0 {
            let share =
                100.0 * self.totals.cached_input_tokens as f64 / self.totals.input_tokens as f64;
            lines.push(format!(
                "Cached input: {} ({share:.0}%)",
                self.totals.cached_input_tokens
            ));
        }
        if self.totals.turns_with_input_count < self.totals.recorded_turns {
            lines.push("Some recorded turns lack input token counts.".into());
        }
        if self.totals.turns_with_output_count < self.totals.recorded_turns {
            lines.push("Some recorded turns lack output token counts.".into());
        }
        if let Some(cost) = self.cost_usd {
            lines.push(format!("Estimated cost: ${cost:.6}"));
        }
        lines.extend(self.by_model.iter().map(|(model, totals)| {
            format!(
                "{model}  {} in  {} out",
                totals.input_tokens, totals.output_tokens
            )
        }));
        lines
    }

    pub fn estimate_cost(&mut self, config: &crate::config::Config) {
        if self.by_model.is_empty() {
            self.cost_usd = None;
            return;
        }
        self.cost_usd = self
            .by_model
            .iter()
            .try_fold(0.0, |sum, (model, totals)| {
                if totals.turns_with_input_count != totals.recorded_turns
                    || totals.turns_with_output_count != totals.recorded_turns
                {
                    return None;
                }
                let cost = config.model_cost(
                    model,
                    totals.input_tokens,
                    totals.output_tokens,
                    totals.cached_input_tokens,
                )?;
                let sum = sum + cost;
                sum.is_finite().then_some(sum)
            })
            .map(crate::config::round_cost);
    }
}

pub fn usage(directory: &Path, id: &str, include_context: bool) -> io::Result<SessionUsage> {
    let path = session_path(directory, id)?;
    let mut usage = SessionUsage {
        id: id.to_owned(),
        totals: TokenTotals::default(),
        by_model: Default::default(),
        cost_usd: None,
        context_tokens: None,
    };
    let mut model = String::new();
    let mut messages = Vec::new();
    read_session(id, BufReader::new(File::open(path)?), |record| {
        replay_export_record(&mut messages, record);
        match field(record, "t") {
            "user" => model.clear(),
            "headless" | "assistant" if !field(record, "model").is_empty() => {
                model = field(record, "model").to_owned();
            }
            "turn_status" => {
                let input = record["input_tokens"].as_u64();
                let output = record["output_tokens"].as_u64();
                if input.is_some() || output.is_some() {
                    let cached = record["cached_input_tokens"].as_u64().unwrap_or(0);
                    let name = record["model"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .or_else(|| (!model.is_empty()).then_some(model.as_str()))
                        .unwrap_or("unknown");
                    usage.record(name, input, output, cached);
                }
            }
            _ => {}
        }
    })?
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "saved session has no metadata"))?;
    usage.context_tokens = include_context.then(|| estimate_context(&messages));
    Ok(usage)
}

fn estimate_context(messages: &[Value]) -> u64 {
    fn count(value: &Value) -> u64 {
        if !replay_truth(value) {
            return 0;
        }
        let characters = value.as_str().map_or_else(
            || value.to_string().chars().count(),
            |text| text.chars().count(),
        );
        (characters as u64 / 4).max(1)
    }

    messages.iter().fold(0, |total: u64, message| {
        if replay_truth(&message["xai_compaction"])
            && let Some(tokens) = message["xai_compacted_tokens"]
                .as_u64()
                .filter(|tokens| *tokens > 0)
        {
            return total.saturating_add(tokens);
        }
        if !message["anthropic_blocks"].is_null() {
            return total.saturating_add(count(&message["anthropic_blocks"]).max(1));
        }
        let total = total.saturating_add(count(&message["reasoning_content"]));
        for key in ["response_items", "gemini_parts"] {
            if !message[key].is_null() {
                return total.saturating_add(count(&message[key]).max(1));
            }
        }
        let attachments = message["attachments"].as_array().map_or(0, Vec::len) as u64;
        message["tool_calls"].as_array().into_iter().flatten().fold(
            total
                .saturating_add(count(&message["content"]))
                .saturating_add(attachments.saturating_mul(1024)),
            |subtotal, call| subtotal.saturating_add(count(&call["arguments"])),
        )
    })
}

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

fn read_transcript(id: &str, reader: impl BufRead) -> io::Result<Transcript> {
    let mut messages = Vec::new();
    #[cfg(unix)]
    let (mut runtime, mut model, mut provider) = (None, None, None);
    #[cfg(unix)]
    let mut tool_rows = Vec::new();
    #[cfg(unix)]
    let mut pending = std::collections::BTreeMap::new();
    #[cfg(unix)]
    let mut sandbox = String::new();
    #[cfg(unix)]
    let mut turn_note = None;
    #[cfg(unix)]
    let mut turn_counts = TurnCounts::default();
    let session = read_session(id, reader, |record| {
        #[cfg(unix)]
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
            messages.push(TranscriptMessage {
                role,
                content: content.to_owned(),
            });
        }
    })?
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "saved session has no metadata"))?;
    #[cfg(unix)]
    if runtime != Some(true) {
        model = None;
        provider = None;
    }
    Ok(Transcript {
        session,
        messages,
        #[cfg(unix)]
        model,
        #[cfg(unix)]
        provider,
        #[cfg(unix)]
        tool_rows,
        #[cfg(unix)]
        turn_note,
        #[cfg(unix)]
        previous_turns: turn_counts.total(),
    })
}
#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
pub fn elapsed_label(total: u64) -> String {
    match total {
        0..60 => format!("{total}s"),
        60..3600 => format!("{}m {}s", total / 60, total % 60),
        _ => format!("{}h {}m {}s", total / 3600, total / 60 % 60, total % 60),
    }
}

#[cfg(unix)]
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
    _lock: Option<File>,
}

#[cfg(unix)]
pub fn clear(directory: &Path, id: &str) -> io::Result<()> {
    let path = session_path(directory, id)?;
    let _lock = lock_session(&path, id)?;
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(unix)]
pub fn name_untitled(directory: &Path, id: &str, title: &str) -> io::Result<()> {
    let path = session_path(directory, id)?;
    let _lock = lock_session(&path, id)?;
    let original = fs::read(&path)?;
    let Some(summary) = read_summary(id, &original[..])? else {
        return Ok(());
    };
    if summary.has_saved_name {
        return Ok(());
    }
    let mut log = original.clone();
    if !log.ends_with(b"\n") {
        log.push(b'\n');
    }
    write_record(&mut log, &json!({"t": "rename", "name": title}))?;
    replace(&path, &log, || {
        if fs::read(&path)? == original {
            Ok(())
        } else {
            Err(io::Error::other("session changed while saving its title"))
        }
    })
}

#[cfg(unix)]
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

fn lock_session(path: &Path, id: &str) -> io::Result<File> {
    // Keep the lock file so concurrent processes lock the same inode.
    let lock = private_file()
        .create(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock()
        .map_err(|error| io::Error::other(format!("could not lock session {id:?}: {error}")))?;
    Ok(lock)
}

#[cfg(unix)]
pub fn aside_history(directory: &Path, id: &str) -> io::Result<Vec<TranscriptMessage>> {
    Ok(prompt_history(&replayed_messages(directory, id)?))
}

#[cfg(unix)]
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
        Ok(Self {
            id: id.to_owned(),
            messages: prompt_history(&messages),
            model,
            provider,
            path,
            resumed: true,
            log,
            _lock: Some(lock),
        })
    }

    pub fn save_empty(directory: &Path, id: &str, workspace: &Path) -> io::Result<()> {
        Self::open_reserved(directory, id, Some(workspace))?.persist(None)
    }

    #[cfg(unix)]
    pub fn ensure_saved(directory: &Path, id: &str, workspace: &Path) -> io::Result<()> {
        match session_path(directory, id) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match Self::save_empty(directory, id, workspace) {
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        session_path(directory, id).map(|_| ())
                    }
                    result => result,
                }
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    pub fn start(&mut self) -> io::Result<()> {
        self.persist(None)?;
        self.resumed = true;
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
            prompt_history(&messages)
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
        })
    }

    #[cfg(unix)]
    pub(crate) fn needs_first_turn_title(&self) -> bool {
        !records(&self.log).any(|record| match field(&record, "t") {
            "user" | "compact" => true,
            "meta" | "rename" => !field(&record, "name").trim().is_empty(),
            _ => false,
        })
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
                "expected an Eirene session export with a messages array",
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
        reply: (&str, Vec<Value>, &str, &[Value]),
        usage: &crate::ollama::Usage,
        seconds: f64,
        finished: SystemTime,
    ) -> io::Result<()> {
        let (response, tool_records, status, files) = reply;
        let prompt = self
            .messages
            .last()
            .expect("the user prompt has been added");
        let original_len = self.log.len();
        let turn_count = previous_turns(&self.log).saturating_add(1);
        let finished = finished
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs_f64();
        if !self.log.ends_with(b"\n") {
            self.log.push(b'\n');
        }
        let mut user = json!({"t": "user", "content": prompt.content});
        if !files.is_empty() {
            user["files"] = json!(files);
        }
        for record in std::iter::once(user).chain(tool_records).chain([
            json!({"t": "assistant", "content": response, "model": model, "provider": provider}),
            json!({
                "t": "turn_status", "status": status, "seconds": seconds,
                "input_tokens": usage.input_tokens, "output_tokens": usage.output_tokens,
                "cached_input_tokens": usage.cached_input_tokens,
                "invalid_tool_calls": usage.invalid_tool_calls,
                "ts": finished, "turn_count": turn_count, "model": model,
            }),
        ]) {
            write_record(&mut self.log, &record)?;
        }

        self.persist(self.resumed.then_some(original_len))
    }

    pub fn save_user_shell(
        mut self,
        command: &str,
        result: &crate::user_shell::Result,
    ) -> io::Result<String> {
        let original_len = self.log.len();
        if !self.log.ends_with(b"\n") {
            self.log.push(b'\n');
        }
        write_record(
            &mut self.log,
            &json!({"t": "user", "content": result.record(command)}),
        )?;
        self.persist(self.resumed.then_some(original_len))?;
        Ok(self.id)
    }

    pub fn recent_work(&self, budget: usize) -> String {
        let mut notes = Vec::new();
        let mut remaining = budget;
        for line in self.log.rsplit(|byte| *byte == b'\n').take(250) {
            if remaining < 80 || notes.len() == 12 {
                break;
            }
            let Ok(record) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if record["t"] != "tool_result" {
                continue;
            }
            let name = record["name"].as_str().unwrap_or_default();
            let failed = record["is_error"] == true;
            if !failed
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
            } else {
                result.lines().next().unwrap_or_default()
            };
            let note = format!(
                "- {name} ({}) {}: {}",
                &label[..label.floor_char_boundary(label.len().min(180))],
                if failed { "failed" } else { "completed" },
                &result[..result.floor_char_boundary(result.len().min(180))],
            );
            if note.len() < remaining {
                remaining -= note.len() + 1;
                notes.push(note);
            }
        }
        notes.reverse();
        notes.join("\n")
    }

    pub fn save_compaction(
        &mut self,
        model: &str,
        summary: &str,
        tail: &[TranscriptMessage],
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
                "t": "compact", "summary": summary, "messages": messages, "model": model,
            }),
        )
        .and_then(|()| self.persist(self.resumed.then_some(original_len)));
        if result.is_err() {
            self.log.truncate(original_len);
            return result;
        }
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
                && fs::read(&self.path)? != self.log[..original_len]
            {
                return Err(io::Error::other("session changed during generation"));
            }
            Ok(())
        })
    }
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
struct SessionSummary {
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

    fn finish(mut self, id: &str) -> Option<Session> {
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

fn visit_summary(summary: &mut SessionSummary, record: &Value) {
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
