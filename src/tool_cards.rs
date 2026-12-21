use serde_json::{Value, json};

pub const DIFF_PREVIEW_LINES: usize = 24;

// Keep the tail compact in activity events and session history. Decode and
// highlight its rows only when the user expands this file.
#[derive(Default)]
struct DiffRows {
    rows: Vec<Value>,
    tail: Vec<u8>,
    hidden: usize,
}

impl DiffRows {
    fn push(&mut self, sign: char, number: u64, text: &str) {
        let row = (sign, number, crate::tui::safe_paste(text));
        if self.rows.len() < DIFF_PREVIEW_LINES {
            self.rows.push(json!(row));
        } else {
            serde_json::to_writer(&mut self.tail, &row).expect("serialize diff line");
            self.hidden += 1;
        }
    }

    fn finish(self, mut change: Value) -> Value {
        change["rows"] = Value::Array(self.rows);
        change["hidden"] = self.hidden.into();
        if self.hidden > 0 {
            change["tail"] = String::from_utf8(self.tail).expect("JSON is UTF-8").into();
        }
        change
    }
}

const PREVIEW_LINES: usize = 14;
const COMMAND_PREVIEW_LINES: usize = 3;

pub fn label(name: &str, args: &Value, workspace: &std::path::Path) -> String {
    let get = |key| args[key].as_str().map(str::trim).filter(|s| !s.is_empty());
    let relative = |path: &str| {
        std::path::Path::new(path)
            .strip_prefix(workspace)
            .ok()
            .and_then(|path| path.to_str())
            .filter(|path| !path.is_empty())
            .unwrap_or(path)
            .to_owned()
    };
    match name {
        "run_command" | "start_process" => {
            let command = get("command").unwrap_or("(empty)");
            match get("workdir") {
                Some(dir) => format!("{command} (in {dir})"),
                None => command.into(),
            }
        }
        "ask_user" => get("question").unwrap_or(name).into(),
        "web_search" => get("query").unwrap_or("(empty search)").into(),
        "web_fetch" | "browser_inspect" | "browser_interact" => {
            get("url").unwrap_or("(empty URL)").into()
        }
        "browser_screenshot" => format!(
            "{} → {}",
            get("url").unwrap_or("(empty URL)"),
            get("path").unwrap_or("(no path)")
        ),
        "http_request" => format!(
            "{} {}",
            get("method").unwrap_or("GET").to_ascii_uppercase(),
            get("url").unwrap_or("(empty URL)")
        ),
        "glob" => format!(
            "{} in {}",
            get("pattern").unwrap_or(""),
            get("path").unwrap_or(".")
        ),
        "remember" => get("fact")
            .unwrap_or("(empty note)")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        "write_stdin" => get("process_id").unwrap_or(name).into(),
        "manage_agent" => get("name")
            .or_else(|| get("agent_id"))
            .or_else(|| get("action"))
            .unwrap_or(name)
            .into(),
        "list_mcp_resources" | "list_mcp_resource_templates" | "read_mcp_resource" => {
            get("uri").or_else(|| get("server")).unwrap_or(name).into()
        }
        "apply_patch" => crate::routines::native_tools::patch_paths(
            workspace,
            args["patch"].as_str().unwrap_or_default(),
            std::time::Duration::from_secs(5),
        )
        .map(|paths| paths.join(", "))
        .unwrap_or_else(|_| "invalid patch".into()),
        "edit_files" => {
            let mut paths = Vec::new();
            for item in args["edits"].as_array().into_iter().flatten() {
                if let Some(path) = item["path"].as_str() {
                    let path = relative(path);
                    if !paths.contains(&path) {
                        paths.push(path);
                    }
                }
            }
            if paths.is_empty() {
                name.into()
            } else {
                let more = paths.len().saturating_sub(3);
                paths.truncate(3);
                let mut label = paths.join(", ");
                if more != 0 {
                    label.push_str(&format!(" +{more} more"));
                }
                label
            }
        }
        "mcp_search" => {
            let query = get("query").unwrap_or("all tools");
            let mut label = format!(
                "“{}”",
                query.split_whitespace().collect::<Vec<_>>().join(" ")
            );
            if let Some(offset) = args["offset"].as_u64().filter(|n| *n > 0) {
                label.push_str(&format!(" · from {}", offset.saturating_add(1)));
            }
            label
        }
        _ if name.starts_with("mcp__") => name.into(),
        _ => get("path")
            .or_else(|| get("pattern"))
            .map_or_else(|| name.into(), relative),
    }
}

pub fn hidden(name: &str) -> bool {
    matches!(
        name,
        "poll_process"
            | "read_output"
            | "list_processes"
            | "stop_process"
            | "write_stdin"
            | "plan"
            | "plan_update"
            | "plan_set_status"
            | "plan_clear"
    )
}

/// The process id when a command result marks the command as still running
/// under background management. Both producers (start_process and a soft
/// timeout adoption) and the transcript watcher agree on this format.
pub fn managed_process_id(result: &str) -> Option<String> {
    let rest = result
        .strip_prefix("Process started: ")
        .or_else(|| result.strip_prefix("Still running as managed process "))?;
    let id = rest
        .split_whitespace()
        .next()?
        .trim_end_matches('.')
        .to_owned();
    (!id.is_empty()).then_some(id)
}

struct Appearance {
    verb: String,
    group: Option<&'static str>,
    quiet: bool,
    command: bool,
}

fn mcp_parts(name: &str) -> Option<(&str, &str)> {
    let name = name.strip_prefix("mcp__")?;
    name.split_once('/').or_else(|| name.split_once("__"))
}

impl Appearance {
    fn new(name: &str) -> Self {
        let base = name
            .strip_prefix("mcp__")
            .and_then(|name| name.rsplit_once("__"))
            .map_or(name, |(_, tool)| tool);
        let (verb, group) = match base {
            "read_file" | "read_attachment" | "Read" | "NotebookRead" => ("Read", Some("files")),
            "read_image" => ("View", Some("files")),
            "list_dir" | "list_files" | "LS" => ("List", Some("folders")),
            "glob" | "Glob" => ("Find", Some("searches")),
            "search_text" | "file_search" | "Grep" => ("Search", Some("searches")),
            "find_symbol" => ("Symbol", Some("searches")),
            "find_references" => ("References", Some("searches")),
            "symbol_info" => ("Symbol", Some("other")),
            "project_info" => ("Inspect", Some("other")),
            "list_processes" => ("Processes", Some("other")),
            "web_search" | "WebSearch" => ("Web search", Some("web")),
            "web_fetch" | "WebFetch" => ("Fetch", Some("web")),
            "load_skill" => ("Skill", None),
            "language_diagnostics" => ("Diagnostics", None),
            "remember" => ("Remember", None),
            "browser_inspect" => ("Inspect", None),
            "browser_interact" => ("Browse", None),
            "browser_screenshot" => ("Screenshot", None),
            "http_request" => ("Request", None),
            "stop_process" => ("Stop", None),
            "delegate_tasks" | "manage_agent" => ("Delegate", None),
            "write_stdin" => ("Send input", None),
            "apply_patch" => ("Patch", None),
            "request_full_access" => ("Access", None),
            "ask_user" => ("Ask", None),
            "write_file" | "Write" => ("Write", None),
            "edit_file" | "edit_files" | "Edit" | "MultiEdit" | "NotebookEdit" => ("Edit", None),
            _ => (base, None),
        };
        let mcp = name.starts_with("mcp_")
            || matches!(
                name,
                "MCP" | "list_mcp_resources" | "list_mcp_resource_templates" | "read_mcp_resource"
            );
        let verb = match name {
            "mcp_search" => "Search MCP tools".into(),
            "list_mcp_resources" => "List MCP resources".into(),
            "list_mcp_resource_templates" => "List MCP templates".into(),
            "read_mcp_resource" => "Read MCP resource".into(),
            _ if mcp => mcp_parts(name).map_or_else(
                || "MCP tool call".into(),
                |(server, tool)| crate::tui::safe_paste(&format!("{server} · {tool}")),
            ),
            _ => verb.into(),
        };
        let group = if mcp { Some("mcp") } else { group };
        Self {
            verb,
            group,
            quiet: group.is_some() || base == "load_skill",
            command: matches!(
                name,
                "run_command" | "start_process" | "Bash" | "BashOutput" | "KillShell"
            ),
        }
    }
}

// Use the original before/after snapshots captured by the recovery journal.
pub fn file_change(path: &std::path::Path, old: Option<&[u8]>, new: &[u8]) -> Option<Value> {
    let mut diff = String::new();
    crate::line_diff::hunk(
        &mut diff,
        std::str::from_utf8(old.unwrap_or_default()).ok()?,
        std::str::from_utf8(new).ok()?,
    );
    let mut card = saved_change(
        &path.to_string_lossy(),
        &diff,
        if old.is_some() { "Update" } else { "Create" },
    );
    card["diff_version"] = 2.into();
    Some(card)
}

pub fn patch_changes(diff: &str, fallback: &str) -> Vec<Value> {
    // Traditional unified diffs omit the Git header. Require a following hunk
    // so removed and added code resembling file headers stays in the hunk.
    static HEADER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^diff --git |^--- [^\n]*\n\+\+\+ [^\n]*\n@@ -").unwrap()
    });
    let mut starts = Vec::new();
    let mut git_header = false;
    for header in HEADER.find_iter(diff) {
        let git = header.as_str().starts_with("diff --git ");
        if git || !git_header {
            starts.push(header.start());
        }
        git_header = git;
    }
    starts.push(diff.len());
    starts
        .windows(2)
        .map(|range| {
            let section = &diff[range[0]..range[1]];
            let mut path = fallback.to_owned();
            for line in section.lines().take_while(|line| !line.starts_with("@@ ")) {
                if let Some(raw) = line
                    .strip_prefix("+++ ")
                    .or_else(|| line.strip_prefix("--- "))
                {
                    let raw = raw.split('\t').next().unwrap_or(raw);
                    if raw != "/dev/null" {
                        let decoded =
                            serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.into());
                        path = decoded
                            .split_once('/')
                            .map_or(decoded.as_str(), |(_, p)| p)
                            .to_owned();
                    }
                } else if let Some(to) = line.strip_prefix("rename to ") {
                    path = serde_json::from_str(to).unwrap_or_else(|_| to.into());
                }
            }
            let hunks = section
                .find("\n@@ ")
                .map_or("", |start| &section[start + 1..]);
            saved_change(&path, hunks, "Waiting")
        })
        .collect()
}

// Older cards stored one oversized replacement when the comparison table
// exceeded 250,000 cells. Recover only complete, contiguous snapshots.
pub(crate) fn restore_change(card: &Value) -> Option<Value> {
    let added = card["added"].as_u64()?;
    let removed = card["removed"].as_u64()?;
    if card["diff_version"].is_number()
        || card["action"] != "Update"
        || added == 0
        || removed == 0
        || added.checked_add(1)?.checked_mul(removed.checked_add(1)?)? <= 250_000
    {
        return None;
    }
    let rows = card["rows"].as_array()?;
    let offset = rows.first()?[1].as_u64()?.checked_sub(1)?;
    let mut before = String::new();
    let mut after = String::new();
    let (mut old, mut new) = (offset, offset);
    let mut append = |row: &Value| -> Option<()> {
        let sign = row[0].as_str()?;
        let text = row[2].as_str()?;
        if !matches!(sign, " " | "-" | "+") || text.contains('\n') {
            return None;
        }
        if sign != "+" {
            old = old.checked_add(1)?;
            before.push_str(text);
            before.push('\n');
        }
        if sign != "-" {
            new = new.checked_add(1)?;
            after.push_str(text);
            after.push('\n');
        }
        (row[1].as_u64()? == if sign == "-" { old } else { new }).then_some(())
    };
    for row in rows {
        append(row)?;
    }
    let mut count = 0;
    for row in serde_json::Deserializer::from_str(card["tail"].as_str()?).into_iter::<Value>() {
        append(&row.ok()?)?;
        count += 1;
    }
    if card["hidden"].as_u64()? != count || old - offset < removed || new - offset < added {
        return None;
    }
    let mut diff = String::new();
    crate::line_diff::hunk(&mut diff, &before, &after);
    let result = saved_change_at(card["path"].as_str()?, &diff, "Update", offset);
    (result["added"].as_u64()? < added && result["removed"].as_u64()? < removed).then_some(result)
}

pub fn saved_change(path: &str, diff: &str, action: &str) -> Value {
    saved_change_at(path, diff, action, 0)
}

fn saved_change_at(path: &str, diff: &str, action: &str, offset: u64) -> Value {
    static HUNK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@").expect("diff hunk")
    });
    let unified = diff.lines().any(|line| HUNK.is_match(line));
    let (mut old, mut new, mut added, mut removed) = (0u64, 0u64, 0, 0);
    let mut started = !unified;
    let mut rows = DiffRows::default();
    for line in diff.lines() {
        if let Some(hunk) = HUNK.captures(line) {
            old = hunk[1].parse().unwrap_or_default();
            new = hunk[2].parse().unwrap_or_default();
            started = true;
            continue;
        }
        if !started || (unified && line.starts_with('\\')) {
            continue;
        }
        let (sign, number, content) = match line.as_bytes().first() {
            Some(b'+') if unified || line.starts_with("+ ") => {
                let row = ('+', new, &line[if unified { 1 } else { 2 }..]);
                new += u64::from(unified);
                added += 1;
                row
            }
            Some(b'-') if unified || line.starts_with("- ") => {
                let row = ('-', old, &line[if unified { 1 } else { 2 }..]);
                old += u64::from(unified);
                removed += 1;
                row
            }
            _ => {
                let row = (
                    ' ',
                    new,
                    if unified {
                        line.strip_prefix(' ').unwrap_or(line)
                    } else {
                        line
                    },
                );
                old += u64::from(unified);
                new += u64::from(unified);
                row
            }
        };
        rows.push(sign, number.saturating_add(offset), content);
    }
    rows.finish(json!({"path": path, "action": action, "added": added, "removed": removed}))
}

pub(crate) fn change_card(changes: &[Value], error: Option<&str>, accessible: bool) -> Value {
    let bullet = if accessible { "*" } else { "•" };
    let corner = if accessible { "`" } else { "└" };
    let mut text = Vec::new();
    let mut paint = Vec::new();
    let plain = |line: String| (line, json!({"sign": " ", "spans": []}));
    for (file, change) in changes.iter().enumerate() {
        let path = crate::tui::safe_paste(change["path"].as_str().unwrap_or_default());
        let action = change["action"].as_str().unwrap_or("Update");
        text.push(format!("{bullet} {action}({path})"));
        let dot = if action == "Waiting" {
            0xffff55u32
        } else {
            0x55ff55u32
        };
        let start = bullet.len() + 1;
        let label = start + action.len() + 1;
        paint.push(json!({"sign": " ", "spans": [
            [0, bullet.len(), dot, "bold"],
            [start, start + action.len(), null, "bold"],
            [label, label + path.len(), null, "underline"]
        ]}));
        let added = format!("+{}", change["added"]);
        let removed = format!("-{}", change["removed"]);
        let offset = 4 + corner.len();
        text.push(format!("  {corner} ({added} {removed})"));
        paint.push(json!({"sign":" ", "spans":[
            [offset, offset + added.len(), 0x55ff55u32, "bold"],
            [offset + added.len() + 1, offset + added.len() + 1 + removed.len(), 0xff5555u32, "bold"]
        ]}));
        let mut highlighter = crate::diff_syntax::DiffHighlighter::new(&path);
        let rows = change["rows"].as_array().map_or(&[][..], Vec::as_slice);
        let expanded = change["expanded"] == true;
        let tail = change["tail"].as_str().unwrap_or_default();
        let hidden = rows.len().saturating_sub(DIFF_PREVIEW_LINES)
            + if tail.is_empty() {
                0
            } else {
                change["hidden"].as_u64().unwrap_or_default() as usize
            };
        let extra = serde_json::Deserializer::from_str(if expanded { tail } else { "" })
            .into_iter::<Value>()
            .map_while(Result::ok);
        let limit = if expanded {
            rows.len()
        } else {
            DIFF_PREVIEW_LINES
        };
        for row in rows.iter().take(limit).cloned().chain(extra) {
            let number = row[1].as_u64().unwrap_or_default();
            let sign = row[0].as_str().unwrap_or(" ");
            let code = crate::diff_syntax::display_code(row[2].as_str().unwrap_or_default());
            let number = if number == 0 {
                String::new()
            } else {
                number.to_string()
            };
            let prefix = format!(" {number:>3} {sign} ");
            let color = match sign {
                "+" => Some(0x55ff55u32),
                "-" => Some(0xff5555u32),
                _ => None,
            };
            let mut spans = vec![json!([0, prefix.len(), color, "dim"])];
            spans.extend(
                highlighter
                    .spans(sign.chars().next().unwrap_or(' '), &code)
                    .into_iter()
                    .map(|(range, color)| {
                        json!([
                            prefix.len() + range.start,
                            prefix.len() + range.end,
                            color,
                            "reset"
                        ])
                    }),
            );
            paint.push(json!({"sign": sign, "spans": spans}));
            text.push(format!("{prefix}{code}"));
        }
        if hidden > 0 {
            let line = if expanded {
                "  … click to collapse".to_owned()
            } else {
                format!("  … {hidden} more lines (click to expand)")
            };
            paint.push(json!({"sign":" ", "spans":[], "toggle":file}));
            text.push(line);
        }
        // Older sessions discarded the tail.
        if tail.is_empty()
            && let Some(lost) = change["hidden"].as_u64().filter(|count| *count > 0)
        {
            let (line, style) = plain(format!("  … {lost} lines unavailable"));
            text.push(line);
            paint.push(style);
        }
    }
    if let Some(error) = error {
        for line in crate::tui::safe_paste(error).lines().take(4) {
            let (line, style) = plain(format!("  {} {line}", if accessible { "x" } else { "✗" }));
            text.push(line);
            paint.push(style);
        }
    }
    json!({"collapsed": text.join("\n"), "diff_rows": paint, "error": error.is_some()})
}

pub fn presentation(event: &Value, completed: bool, accessible: bool) -> Option<Value> {
    let name = event["display_name"]
        .as_str()
        .or_else(|| event["name"].as_str())?;
    if event["auto_group"] != true && hidden(name) {
        return None;
    }
    if let Some(changes) = event["changes"].as_array().filter(|rows| !rows.is_empty()) {
        let error = (event["error"] == true).then(|| event["result"].as_str().unwrap_or_default());
        return Some(change_card(changes, error, accessible));
    }
    let kind = Appearance::new(name);
    let target = crate::tui::safe_paste(event["label"].as_str().unwrap_or_default());
    let mut detail = crate::tui::safe_paste(event["result"].as_str().unwrap_or_default());
    let mut server = mcp_parts(name).map(|(server, _)| server.to_owned());
    let mut outcome = String::new();
    if name == "mcp_search"
        && completed
        && event["error"] != true
        && let Ok(data) = serde_json::from_str::<Value>(&detail)
    {
        if let Some(results) = data["results"].as_array() {
            let ids = results
                .iter()
                .filter_map(|row| row["id"].as_str())
                .collect::<Vec<_>>();
            if let Some((first, _)) = ids.first().and_then(|id| id.split_once('/'))
                && ids
                    .iter()
                    .all(|id| id.split_once('/').is_some_and(|(s, _)| s == first))
            {
                server = Some(first.to_owned());
            }
            outcome = match (ids.len(), data["next_offset"].is_number()) {
                (0, _) => "No matches".into(),
                (n, true) => format!("{n}+ matches"),
                (1, _) => "1 match".into(),
                (n, _) => format!("{n} matches"),
            };
            detail = crate::tui::safe_paste(&ids.join("\n"));
        } else if let Some(id) = data["id"].as_str() {
            server = id.split_once('/').map(|(server, _)| server.to_owned());
            outcome = "Schema".into();
            let description = data["description"].as_str().unwrap_or_default();
            let schema = serde_json::to_string_pretty(&data["inputSchema"]).unwrap_or_default();
            detail = crate::tui::safe_paste(&format!("{description}\n{schema}"));
        }
    }
    let failed = event["error"] == true;
    let pending = kind.command && completed && managed_process_id(&detail).is_some();
    let seconds = event["seconds"].as_f64().unwrap_or_default();
    let bullet = if accessible { "*" } else { "•" };
    let corner = if accessible { "`" } else { "└" };
    let fail = if accessible { "x" } else { "✗" };
    let render = |prefix: &str, grouped: bool, expanded: bool| {
        let mut line = prefix.to_owned();
        line.push_str(if kind.command {
            if !completed || pending {
                "Running"
            } else if failed {
                "Failed"
            } else {
                "Ran"
            }
        } else {
            &kind.verb
        });
        if kind.command || (!target.is_empty() && target != name) {
            line.push(' ');
            if kind.command && !expanded {
                let compact = target.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut chars = compact.chars();
                line.extend(chars.by_ref().take(78));
                if chars.next().is_some() {
                    line.push('…');
                }
            } else {
                line.push_str(if target.is_empty() {
                    "(empty)"
                } else {
                    &target
                });
            }
        }
        if !outcome.is_empty() {
            line.push_str(&format!(" · {outcome}"));
        }
        if completed && seconds >= 1.0 {
            line.push_str(&format!("  {seconds:.0}s"));
        }
        if failed && !kind.command {
            line.push_str(&format!("  {fail}"));
        }
        if !completed && grouped {
            line.push_str("  …");
        }
        if kind.quiet && (!detail.is_empty() || kind.group != Some("mcp")) {
            line.push(' ');
            line.push(match (accessible, expanded) {
                (true, true) => '^',
                (true, false) => 'v',
                (false, true) => '▴',
                (false, false) => '▾',
            });
        }
        if kind.quiet && !expanded && !failed {
            return line;
        }
        let detail = detail.trim_end_matches(['\n', '\r']);
        let lines: Vec<_> = detail
            .lines()
            .map(str::trim_end)
            .filter(|line| kind.command || (kind.quiet && expanded) || !line.is_empty())
            .collect();
        let mut rows = Vec::new();
        if kind.command && lines.len() > COMMAND_PREVIEW_LINES + 1 {
            if expanded {
                rows.extend(lines.iter().map(|line| (*line).to_owned()));
                rows.push("(click to collapse)".into());
            } else {
                let hidden = lines.len() - COMMAND_PREVIEW_LINES;
                rows.push(format!("… +{hidden} lines (click to expand)"));
                rows.extend(lines[hidden..].iter().map(|line| (*line).to_owned()));
            }
        } else if !kind.command && !(kind.quiet && expanded) && lines.len() > PREVIEW_LINES {
            rows.extend(lines[..4].iter().map(|line| (*line).to_owned()));
            rows.push(format!("… {} lines hidden …", lines.len() - PREVIEW_LINES));
            rows.extend(
                lines[lines.len() - (PREVIEW_LINES - 5)..]
                    .iter()
                    .map(|line| (*line).to_owned()),
            );
        } else {
            rows.extend(lines.iter().map(|line| (*line).to_owned()));
        }
        for (index, row) in rows.iter().enumerate() {
            line.push('\n');
            if grouped {
                line.push_str("      ");
            } else if index == 0 {
                line.push_str(&format!("  {corner} "));
            } else {
                line.push_str("    ");
            }
            line.push_str(row);
        }
        line
    };
    let card = |prefix: &str, grouped| {
        json!({
            "collapsed": render(prefix, grouped, false),
            "expanded": (kind.quiet || kind.command).then(|| render(prefix, grouped, true)),
        })
    };
    let mut value = card(&format!("{bullet} "), false);
    value["error"] = json!(failed);
    value["pending"] = json!(pending);
    if let Some(group) = kind.group {
        if group == "mcp" {
            value["mcp_search"] = json!(name == "mcp_search");
            if name == "mcp_search" && target != name {
                value["query"] = json!(target.chars().take(40).collect::<String>());
            }
            value["server"] = json!(server.map(|s| {
                crate::tui::safe_paste(&s)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            }));
        }
        value["group_kind"] = json!(group);
        value["first"] = card(&format!("  {corner} "), true);
        value["following"] = card("    ", true);
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_process_markers_are_recognized_by_both_producers() {
        assert_eq!(
            managed_process_id("Process started: abc123").as_deref(),
            Some("abc123")
        );
        assert_eq!(
            managed_process_id(
                "Still running as managed process abc123. The command outlived its 0.2s foreground limit."
            )
            .as_deref(),
            Some("abc123")
        );
        assert_eq!(managed_process_id("plain command output"), None);
        // Process management stays invisible in the transcript.
        assert!(hidden("poll_process") && hidden("list_processes"));
        assert!(hidden("stop_process") && hidden("write_stdin"));
        assert!(!hidden("run_command") && !hidden("start_process"));
    }

    #[test]
    fn distant_edits_preserve_numbers_and_repair_saved_cards() {
        let middle = "unchanged\n".repeat(12_000);
        let before = format!("first\n{middle}last\n");
        let after = format!("new\nextra\n{middle}end\n");
        let card = file_change("file".as_ref(), Some(before.as_bytes()), after.as_bytes()).unwrap();
        assert_eq!(card["added"], 3);
        assert_eq!(card["removed"], 2);
        assert_eq!(card["rows"].as_array().unwrap().len(), 11);
        let mut rows = DiffRows::default();
        for (sign, source) in [('-', before), ('+', after)] {
            for (i, line) in source.lines().enumerate() {
                rows.push(sign, 1996 + i as u64, line);
            }
        }
        let legacy =
            rows.finish(json!({"path":"file","action":"Update","added":12003,"removed":12002}));
        let fixed = restore_change(&legacy).unwrap();
        assert_eq!(fixed["added"], 3);
        assert_eq!(fixed["removed"], 2);
        assert_eq!(fixed["rows"][0][1], 1996);
        assert_eq!(fixed["rows"][10][1], 13998);
    }

    #[test]
    fn patch_waiting_uses_the_completed_diff_layout_with_a_yellow_dot() {
        let diff = "--- a/.hidden/MAP.md\n+++ b/.hidden/MAP.md\n@@ -1 +1 @@\n-old\n+new\n";
        let mut event = json!({"name":"apply_patch","changes":patch_changes(diff, "fallback")});
        let waiting = presentation(&event, false, false).unwrap();
        let text = waiting["collapsed"].as_str().unwrap();
        assert_eq!(text.lines().next(), Some("• Waiting(.hidden/MAP.md)"));
        assert_eq!(
            waiting["diff_rows"][0]["spans"][0],
            json!([0, "•".len(), 0xffff55u32, "bold"])
        );
        assert_eq!(waiting["diff_rows"][2]["sign"], "-");
        assert_eq!(waiting["diff_rows"][3]["sign"], "+");
        event["changes"][0] = file_change(
            std::path::Path::new(".hidden/MAP.md"),
            Some(b"old\n"),
            b"new\n",
        )
        .unwrap();
        let finished = presentation(&event, true, false).unwrap();
        assert_eq!(finished["collapsed"], text.replacen("Waiting", "Update", 1));
        assert_eq!(finished["diff_rows"][0]["spans"][0][2], 0x55ff55u32);
    }

    #[test]
    fn php_update_card_highlights_code_after_the_opening_tag() {
        let change = file_change(
            std::path::Path::new("phpinfo.php"),
            Some(b"<?php\n$ip = $_SERVER['REMOTE_ADDR'] ?? 'Unknown';\necho 'Your IP address is: ' . htmlspecialchars($ip, ENT_QUOTES, 'UTF-8');\n"),
            b"<?php\nphpinfo();\n",
        )
        .unwrap();
        let event = json!({"name": "edit_file", "changes": [change]});
        let card = presentation(&event, true, false).unwrap();
        let text = card["collapsed"].as_str().unwrap();
        for (index, token) in [(3, "Unknown"), (4, "echo"), (5, "phpinfo")] {
            let line = text.lines().nth(index).unwrap();
            let spans = card["diff_rows"][index]["spans"].as_array().unwrap();
            assert!(
                spans[1..].iter().any(|span| {
                    let start = span[0].as_u64().unwrap() as usize;
                    let end = span[1].as_u64().unwrap() as usize;
                    line[start..end].contains(token)
                }),
                "missing color for {token}: {spans:?}"
            );
        }
    }

    #[test]
    fn update_card_highlights_rust_tokens_on_both_sides() {
        let change = file_change(
            std::path::Path::new("src/example.rs"),
            Some("\tfn greet() { println!(\"café\"); }\n".as_bytes()),
            "\tfn greet() { println!(\"bonjour\"); }\n".as_bytes(),
        )
        .unwrap();
        let event = json!({"name": "edit_file", "changes": [change]});
        let card = presentation(&event, true, false).unwrap();
        let text = card["collapsed"].as_str().unwrap();
        let paint = card["diff_rows"].as_array().unwrap();
        for (index, sign) in [(2, "-"), (3, "+")] {
            let line = text.lines().nth(index).unwrap();
            assert!(line.contains("     fn"));
            assert!(!line.contains('\t'));
            assert_eq!(paint[index]["sign"], sign);
            let spans = paint[index]["spans"].as_array().unwrap();
            let colors: Vec<_> = spans[1..]
                .iter()
                .map(|span| {
                    let start = span[0].as_u64().unwrap() as usize;
                    let end = span[1].as_u64().unwrap() as usize;
                    (&line[start..end], span[2].as_u64().unwrap())
                })
                .collect();
            let keyword = colors.iter().find(|(token, _)| *token == "fn").unwrap();
            let string = colors
                .iter()
                .find(|(token, _)| token.contains("café") || token.contains("bonjour"))
                .unwrap();
            assert_ne!(keyword.1, string.1);
        }
    }

    #[test]
    fn read_rows_fold_and_show_failures() {
        let event = json!({"name":"read_file","label":"sample.txt","result":"private line\nmore","seconds":1.1});
        let card = presentation(&event, true, false).unwrap();
        assert_eq!(card["group_kind"], "files");
        assert_eq!(card["collapsed"], "• Read sample.txt  1s ▾");
        assert_eq!(
            card["first"]["expanded"],
            "  └ Read sample.txt  1s ▴\n      private line\n      more"
        );
        let failed = presentation(
            &json!({"name":"read_file", "result":"missing", "error":true}),
            true,
            true,
        )
        .unwrap();
        assert_eq!(failed["collapsed"], "* Read  x v\n  ` missing");
    }

    #[test]
    fn command_rows_use_the_python_tail_preview() {
        let card = presentation(&json!({"name":"run_command","label":"printf rows","result":"one\ntwo\nthree\nfour\nfive"}), true, false).unwrap();
        assert_eq!(
            card["collapsed"],
            "• Ran printf rows\n  └ … +2 lines (click to expand)\n    three\n    four\n    five"
        );
        assert!(
            card["expanded"]
                .as_str()
                .unwrap()
                .ends_with("(click to collapse)")
        );
    }
}
