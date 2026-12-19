use crate::providers::{ToolCall, ToolResult};
use serde_json::Value;
mod history;
mod progress;
pub(crate) mod transcript;
mod verification;
pub use history::ActiveHistory;
pub(crate) use history::ceiling;
pub(crate) use progress::Progress;
pub use verification::Verification;

use std::io;

#[derive(Debug)]
struct Incomplete(String);

impl std::fmt::Display for Incomplete {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}
impl std::error::Error for Incomplete {}

pub fn incomplete(reason: impl Into<String>) -> io::Error {
    io::Error::other(Incomplete(reason.into()))
}

pub fn is_incomplete(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.is::<Incomplete>())
}

pub fn check_completion(usage: &crate::providers::Usage) -> io::Result<()> {
    if usage.truncated {
        return Err(incomplete(
            "The response or token budget ended before a complete answer. Resume from the saved evidence.",
        ));
    }
    Ok(())
}

// Keep the same tool vocabulary for interactive, scheduled and delegated turns.
#[cfg_attr(windows, allow(dead_code))]
pub fn select_tools(specs: &mut Vec<Value>, model: &str, extended: bool) {
    specs.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    if extended {
        return;
    }
    let model = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let patch_model =
        model.starts_with("gpt-5") || model.starts_with("gpt-6") || model.starts_with("codex-");
    specs.retain(|spec| match spec["name"].as_str() {
        Some("ask_agent" | "workspace_context" | "edit_files") => false,
        Some("apply_patch") => patch_model,
        Some("edit") => !patch_model,
        _ => true,
    });
}

// Keep optional integrations out of a tight prompt when the model would
// otherwise have too little space for the task. Explicit groups bypass this.
#[cfg(unix)]
pub fn fit_catalog(specs: &mut Vec<Value>, window: u32) {
    let bytes = specs
        .iter()
        .map(|spec| spec.to_string().len())
        .sum::<usize>();
    let target = window as usize;
    if bytes <= target {
        return;
    }
    let mut remaining = bytes;
    for group in [
        &["language_diagnostics", "symbol_info", "remember"][..],
        &["start_process", "write_stdin", "stop_process"][..],
        &[
            "browser_screenshot",
            "browser_interact",
            "browser_inspect",
            "http_request",
        ][..],
    ] {
        specs.retain(|spec| {
            if group.contains(&spec["name"].as_str().unwrap_or_default()) {
                remaining = remaining.saturating_sub(spec.to_string().len());
                false
            } else {
                true
            }
        });
        if remaining <= target {
            break;
        }
    }
}

pub fn system_prompt(specs: &[Value]) -> String {
    let has = |name: &str| specs.iter().any(|spec| spec["name"] == name);
    let mut guidance = Vec::new();
    if has("read") {
        guidance.push(
            "- Inspect narrow paths with read, glob and grep. Include context when locating edits.",
        );
    }
    if has("shell") || has("run_command") {
        guidance.push("- Prefer inspection tools. Run builds and tests directly in the shell. Keep verify labels stable across retries. Poll or stop timed-out commands while continuing other work.");
    } else if has("read") {
        guidance.push("- This session has no shell. If a required operation is unavailable, tell the parent or user immediately which operation they must perform. Do not search unrelated files for a workaround.");
    }
    if has("read_image") {
        guidance.push("- Inspect images and authorized screenshots with read_image.");
    }
    if has("write") {
        guidance.push("- Use write for whole files.");
    }
    if has("edit") {
        guidance.push("- Use edit for exact replacements. Match uniquely unless using replaceAll.");
    }
    if has("apply_patch") {
        guidance.push("- Use apply_patch with exact context or numbered Git diff hunks.");
    }
    if has("delegate_tasks") || has("ask_agent") || has("manage_agent") {
        guidance.push("- Delegate only on request. Specialists default to workspace inspection. Handle commands, downloads, edits and verification yourself.");
    }
    include_str!("agent_prompt.txt").replace("${TOOL_GUIDANCE}", &guidance.join("\n"))
}

pub fn translate<'a>(name: &'a str, args: &Value) -> (&'a str, Value) {
    let mut params = args.clone();
    let internal = match name {
        "read" => {
            if let Some(offset) = args["offset"].as_u64() {
                params["offset"] = (offset.saturating_sub(1)).into();
            }
            "read_file"
        }
        "grep" => "search_text",
        "shell" => {
            if let Some(timeout) = args.get("timeout").filter(|value| !value.is_null()) {
                params["timeout_ms"] = timeout.clone();
                if let Some(ms) = timeout.as_u64() {
                    params["timeout"] = ms.div_ceil(1000).into();
                }
            }
            "run_command"
        }
        "edit" => {
            for (key, internal) in [
                ("oldString", "old_string"),
                ("newString", "new_string"),
                ("replaceAll", "replace_all"),
            ] {
                if let Some(value) = params.as_object_mut().and_then(|object| object.remove(key)) {
                    params[internal] = value;
                }
            }
            "edit_file"
        }
        "write" => "write_file",
        _ => name,
    };
    (internal, params)
}

pub fn dispatch(call: ToolCall<'_>, name: &str, args: &Value) -> io::Result<ToolResult> {
    let (internal, params) = translate(name, args);
    call(internal, &params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn default_catalog_and_prompt_agree() {
        for (model, expected) in [("openai/gpt-5.2", "apply_patch"), ("qwen", "edit")] {
            let mut tools = [
                "edit",
                "apply_patch",
                "workspace_context",
                "ask_agent",
                "edit_files",
            ]
            .map(|name| json!({"name":name}))
            .to_vec();
            select_tools(&mut tools, model, false);
            assert_eq!(tools, vec![json!({"name":expected})]);
            assert!(system_prompt(&tools).contains(expected));
        }
    }
    #[test]
    fn units_are_translated_once() {
        assert_eq!(
            translate("read", &json!({"offset":2})),
            ("read_file", json!({"offset":1}))
        );
        assert_eq!(
            translate("shell", &json!({"timeout":1250})),
            ("run_command", json!({"timeout_ms":1250,"timeout":2}))
        );
        for invalid in [json!(0), json!(3600001), json!(-1), json!("invalid")] {
            assert_eq!(
                translate("shell", &json!({"timeout":invalid})).1["timeout_ms"],
                invalid
            );
        }
    }
}
