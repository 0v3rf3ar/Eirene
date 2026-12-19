//! Shared provider API and model request loop.
//!
//! Protocol maps saved provider IDs to endpoints. Catalog and limits handle
//! model discovery. Each turn builds a request, sends it through transport,
//! decodes the stream and dispatches tools through tool_wire. Provider modules
//! own service-specific behavior such as ChatGPT session headers.
#[cfg(unix)]
mod accounts;
mod anthropic;
mod catalog;
pub(crate) mod chatgpt;
#[cfg(not(target_env = "musl"))]
pub(crate) mod copilot;
#[cfg(target_env = "musl")]
#[path = "copilot_unsupported.rs"]
pub(crate) mod copilot;
mod deepseek;
mod gemini;
mod http;
#[cfg(unix)]
mod huggingface;
mod limits;
mod metadata;
mod metrics;
mod ollama;
mod openrouter;
mod protocol;
mod rate_limits;
pub(crate) mod reasoning;
mod request;
mod stream;
#[cfg(test)]
mod tests;
mod tool_wire;
mod transport;
mod xai;

use crate::cancellation::Cancellation;
use crate::sessions::TranscriptMessage;
#[cfg(unix)]
pub use accounts::AccountEndpoint;
#[cfg(unix)]
pub use anthropic::anthropic_fast_cooling;
pub use catalog::{discover_models, models};
#[cfg(unix)]
pub use chatgpt::background_effort;
pub use deepseek::DeepSeekEffort;
use deepseek::deepseek_levels;
pub(crate) use http::percent_encode;
#[cfg(unix)]
pub use huggingface::huggingface_prices;
pub(crate) use limits::{ModelLimits, from_catalog, model_limits};
use metadata::PROMPT_PROBE_TIMEOUT;
pub use metrics::Usage;
use ollama::advertised_context;
pub use protocol::Protocol;
use serde_json::{Value, json};
use std::io;
use std::time::{Duration, Instant};
#[cfg(test)]
use stream::{StreamEnd, read_provider_stream_with_shape};

pub struct ReasoningOption {
    pub key: String,
    pub label: String,
    pub hint: String,
}

pub(crate) fn is_standard_reasoning_effort(effort: &str) -> bool {
    matches!(
        effort,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    )
}

fn deadline_error(seconds: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("run exceeded {seconds}s and was stopped"),
    )
}

pub(crate) fn token_budget_reached(limit: Option<u32>, usage: &Usage) -> bool {
    limit.is_some_and(|budget| {
        usage
            .total_tokens
            .unwrap_or_else(|| usage.input_tokens.saturating_add(usage.output_tokens))
            >= u64::from(budget)
    })
}

pub type AskUser<'a> = &'a dyn Fn(&str, Vec<String>, bool) -> io::Result<Option<String>>;

#[derive(serde::Serialize)]
pub struct ToolResult {
    pub output: String,
    pub error: bool,
    pub image: Option<Value>,
}

impl ToolResult {
    pub(crate) fn invalid(output: &str) -> Self {
        Self {
            output: output.to_owned(),
            error: true,
            image: None,
        }
    }
}

pub type ToolCall<'a> = &'a dyn Fn(&str, &Value) -> io::Result<ToolResult>;

pub type ToolBatch<'a> = &'a dyn Fn(&[(String, Value)]) -> io::Result<Vec<ToolResult>>;

pub struct ResponseTools<'a> {
    pub specs: &'a [Value],
    pub call: ToolCall<'a>,
    pub batch: Option<ToolBatch<'a>>,
    pub background: &'a dyn Fn(&str) -> io::Result<Option<String>>,
}

#[derive(Clone, Copy, Default)]
pub struct PromptOptions<'a> {
    pub effort_override: Option<&'a str>,
    pub progress: Option<&'a dyn Fn(&Usage)>,
    pub window: Option<u32>,
    pub limits: ModelLimits,
    pub session_id: Option<&'a str>,
    pub config: Option<&'a crate::config::Config>,
    pub ask_user: Option<AskUser<'a>>,
    pub user_wait: Option<&'a crate::turn::UserWait>,
    pub connection_notice: Option<&'a dyn Fn(String)>,
    pub response_tools: Option<&'a ResponseTools<'a>>,
    pub project_notes: Option<&'a str>,
    pub system_override: Option<&'a str>,
    pub attachment_manifest: Option<&'a str>,
    pub protocol: Protocol,
    pub timeout: Option<u32>,
    pub max_tokens: Option<u32>,
    pub max_steps: Option<u32>,
    pub token_budget: Option<u32>,
    pub context_resolved: bool,
    pub context_tokens: Option<u32>,
    pub think: Option<bool>,
    pub deepseek_effort: Option<DeepSeekEffort>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FastTier {
    Anthropic { beta: bool },
    Priority(String),
    Copilot,
    OpenRouterLatency,
}

fn official_endpoint(endpoint: Option<&str>, host: &str) -> bool {
    endpoint.is_none_or(|url| {
        url.trim()
            .strip_prefix("https://")
            .and_then(|url| url.split(['/', '?', '#']).next())
            .is_some_and(|authority| authority.eq_ignore_ascii_case(host))
    })
}

pub fn fast_tier(
    protocol: Protocol,
    endpoint: Option<&str>,
    model: &str,
    cancellation: Option<&Cancellation>,
) -> io::Result<Option<FastTier>> {
    let model_key = model.trim().to_ascii_lowercase();
    let tier = match protocol {
        Protocol::OpenRouter if !model_key.is_empty() => Some(FastTier::OpenRouterLatency),
        Protocol::Copilot if model_key == "auto" => Some(FastTier::Copilot),
        Protocol::Anthropic if official_endpoint(endpoint, "api.anthropic.com") => {
            let name = model_key.strip_prefix("claude-").unwrap_or(&model_key);
            ["opus-5-5", "opus-5", "opus-4-8"]
                .into_iter()
                .find(|base| {
                    name == *base
                        || name
                            .strip_prefix(base)
                            .and_then(|tail| tail.strip_prefix('-'))
                            .is_some_and(|date| {
                                date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit())
                            })
                })
                .map(|name| FastTier::Anthropic {
                    beta: name != "opus-5-5",
                })
        }
        Protocol::OpenAi if official_endpoint(endpoint, "api.openai.com") => {
            ["gpt-4.1", "gpt-4o", "gpt-5", "gpt-6", "o3", "o4-mini"]
                .into_iter()
                .any(|base| {
                    model_key
                        .strip_prefix(base)
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with(['-', '.']))
                })
                .then(|| FastTier::Priority("priority".into()))
        }
        Protocol::ChatGptPlan => {
            let timeout = Duration::from_secs(15);
            let key = chatgpt::access_token(cancellation, timeout)?;
            chatgpt::fast_tier(model, &key, timeout, cancellation)?.map(FastTier::Priority)
        }
        _ => None,
    };
    Ok(tier)
}

pub fn prompt(
    base_url: Option<&str>,
    model: &str,
    api_key: Option<&str>,
    messages: &[TranscriptMessage],
    options: PromptOptions<'_>,
    cancellation: Option<&Cancellation>,
    on_text: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Usage> {
    let started = Instant::now();
    let previously_waited = options
        .user_wait
        .map_or(Duration::ZERO, crate::turn::UserWait::elapsed);
    let elapsed = || {
        let wall_time = started.elapsed();
        options.user_wait.map_or(wall_time, |clock| {
            clock.active_time(wall_time, previously_waited)
        })
    };
    let deadline = options
        .timeout
        .map(|seconds| Duration::from_secs(u64::from(seconds)));
    let protocol = options.protocol;
    if let Some(cancellation) = cancellation {
        cancellation.check()?;
    }
    let fallback_config = options.config.is_none().then(crate::config::Config::load);
    let config = options
        .config
        .or_else(|| fallback_config.as_ref()?.as_ref().ok());
    let remaining = || deadline.map_or(Duration::MAX, |limit| limit.saturating_sub(elapsed()));
    let fast = config.filter(|config| config.fast_mode()).and_then(|_| {
        if protocol == Protocol::ChatGptPlan {
            let key =
                chatgpt::access_token(cancellation, remaining().min(PROMPT_PROBE_TIMEOUT)).ok()?;
            let time = deadline.map_or(PROMPT_PROBE_TIMEOUT, |duration| {
                duration.saturating_sub(elapsed()).min(PROMPT_PROBE_TIMEOUT)
            });
            if time < Duration::from_millis(1) {
                return None;
            }
            chatgpt::fast_tier(model, &key, time, cancellation)
                .ok()
                .flatten()
                .map(FastTier::Priority)
        } else {
            fast_tier(protocol, base_url, model, cancellation)
                .ok()
                .flatten()
        }
    });
    if protocol == Protocol::DeepSeek
        && let Some(level) = options
            .deepseek_effort
            .and_then(DeepSeekEffort::request_value)
    {
        let timeout = Duration::from_secs(15).min(deadline.unwrap_or(Duration::MAX));
        if deepseek_levels(base_url, api_key, model, cancellation, timeout)
            .is_ok_and(|supported| !supported.contains(&level))
        {
            return Err(io::Error::other(format!(
                "{model} no longer supports {level:?} thinking effort; select it again with /model"
            )));
        }
    }
    let mut history = chat_messages(messages);
    if let Some(files) = options.attachment_manifest
        && let Some(message) = history.last_mut()
    {
        message.content.push_str(files);
    }
    if let Some(system) = options.system_override {
        if let Some(first) = history.first_mut().filter(|row| row.role == "system") {
            first.content = system.to_owned();
        } else {
            history.insert(
                0,
                TranscriptMessage {
                    role: "system",
                    content: system.to_owned(),
                },
            );
        }
    }

    if let Some(notes) = options.project_notes {
        match history.first_mut() {
            Some(system) if system.role == "system" => {
                system.content.push_str("\n\n");
                system.content.push_str(notes);
            }
            _ => history.insert(
                0,
                TranscriptMessage {
                    role: "system",
                    content: notes.to_owned(),
                },
            ),
        }
    }
    let options = PromptOptions { config, ..options };
    if protocol == Protocol::Copilot {
        let remaining = deadline.map(|duration| duration.saturating_sub(elapsed()));
        return crate::providers::copilot::prompt(
            model,
            &history,
            remaining,
            cancellation,
            options,
            copilot_capi(config, model, fast == Some(FastTier::Copilot)),
            on_text,
        );
    }
    let mut options = options;
    if let Some(context_tokens) = options.context_tokens {
        let show_timeout = PROMPT_PROBE_TIMEOUT.min(deadline.unwrap_or(Duration::MAX));
        let limit = (!options.context_resolved)
            .then(|| {
                advertised_context(base_url, model, show_timeout, api_key, cancellation)
                    .ok()
                    .flatten()
            })
            .flatten();
        options.context_tokens = Some(limit.map_or(context_tokens, |n| n.min(context_tokens)));
    }
    if let Some(cancellation) = cancellation {
        cancellation.check()?;
    }
    let (mut body, target) = request::build(base_url, model, history, options, fast)?;
    let wire = target.wire;
    let mut transport =
        transport::Transport::new(target, api_key, options, cancellation, &remaining);
    let mut on_text = on_text;
    let reply_limit = options.limits.output.unwrap_or(u32::MAX);
    let window = options
        .window
        .or(options.limits.context)
        .unwrap_or_else(|| {
            if protocol.uses_ollama() {
                4096
            } else {
                128_000
            }
        });
    let mut usage = Usage::default();
    let mut active = crate::agent_loop::ActiveHistory::new(&body, wire.history_key());
    active.set_input_limit(options.limits.input);
    active.set_policy(options.config);
    let mut recoveries = 0;
    let mut invalid_rounds = 0;
    for round in 0u64.. {
        if let Some(limit) = options.max_steps
            && round >= u64::from(limit)
        {
            return Err(crate::agent_loop::incomplete(format!(
                "Tool round limit reached ({limit}). Work may be incomplete. Resume the session to continue from saved results."
            )));
        }
        if let Some(cancel) = cancellation {
            cancel.check()?;
        }
        if round > 0
            && let Some(budget) = options.token_budget
        {
            let spent = usage
                .total_tokens
                .unwrap_or_else(|| usage.input_tokens.saturating_add(usage.output_tokens));
            let remaining =
                u64::from(budget.min(reply_limit)).min(u64::from(budget).saturating_sub(spent));
            active.reset_reply_cap();
            request::set_reply_cap(&mut body, wire, remaining);
        }
        if options.response_tools.is_some() {
            active.steer_user(&mut body, cancellation);
        }
        active.prepare(&mut body, window, &mut usage)?;
        if let Some(progress) = options.progress {
            progress(&usage);
        }
        let mut overflows = 0;
        let mut stream = loop {
            let mut published = false;
            let response = transport.request(&mut body, &mut |chunk| {
                published |= !chunk.is_empty();
                on_text(chunk)
            });
            match response {
                Err(error)
                    if !published
                        && overflows < 2
                        && crate::turn::context_overflow(&error)
                        && active.recover_overflow(&mut body, &mut usage) =>
                {
                    overflows += 1;
                    active.prepare(&mut body, window, &mut usage)?;
                    if let Some(progress) = options.progress {
                        progress(&usage);
                    }
                }
                Err(error) => {
                    usage.retries = usage.retries.saturating_add(transport.pending_retries());
                    if let Some(progress) = options.progress {
                        progress(&usage);
                    }
                    return Err(error);
                }
                Ok(stream) => break stream,
            }
        };
        active.report(&stream.usage);
        usage.observe(&stream.usage);
        usage.truncated |= token_budget_reached(options.token_budget, &usage);
        if let Some(progress) = options.progress {
            progress(&usage);
        }
        let Some(tools) = options.response_tools else {
            return Ok(usage);
        };
        if token_budget_reached(options.token_budget, &usage) {
            return Ok(usage);
        }
        active.begin_exchange(&body);
        if !stream.response_items.is_empty() {
            active.remember_progress(&stream.text);
        }
        let invalid_before = usage.invalid_tool_calls;
        let calls = if stream.usage.truncated {
            Some(Vec::new())
        } else {
            wire.calls(&mut stream, tools.specs, round)
        };
        let malformed = calls.is_none();
        if malformed {
            usage.invalid_tool_calls = usage.invalid_tool_calls.saturating_add(1);
        }
        let result = wire.dispatch(
            calls.as_deref().unwrap_or_default(),
            tools,
            cancellation,
            &mut active,
            &mut usage,
            options.limits.vision,
        );
        if let Some(progress) = options.progress {
            progress(&usage);
        }
        let exchange = result?;
        let has_results = !exchange.results.is_empty();
        let steering = cancellation.is_some_and(Cancellation::has_steering);
        if !steering
            && (malformed
                || has_results
                    && usage.invalid_tool_calls - invalid_before == exchange.results.len() as u64)
        {
            invalid_rounds += 1;
            if invalid_rounds >= 3 {
                return Err(crate::agent_loop::incomplete(
                    "The provider repeatedly returned invalid tool calls. No valid action was available in the last three rounds.",
                ));
            }
        } else {
            invalid_rounds = 0;
        }
        let interrupted = stream.usage.truncated || malformed;
        let continuation = if has_results || steering {
            recoveries = 0;
            None
        } else if malformed {
            Some("The previous tool request had missing or conflicting call IDs, names or argument fragments. Nothing was run. Send complete calls with distinct IDs and valid JSON arguments.".to_owned())
        } else if interrupted || stream.text.trim().is_empty() {
            if recoveries >= 2 {
                return Err(crate::agent_loop::incomplete(
                    "The provider returned no complete answer after two continuation attempts.",
                ));
            }
            recoveries += 1;
            Some("Continue the original request from the last complete action. Use tools for remaining work or give the verified result and any blocker. Do not repeat completed actions.".to_owned())
        } else if let Some(message) = (tools.background)(&stream.text)? {
            recoveries = 0;
            Some(message)
        } else {
            return Ok(usage);
        };
        if !has_results && !stream.text.is_empty() {
            on_text("\n\n")?;
        }
        wire.append(&mut body, stream, exchange, continuation, interrupted);
    }
    unreachable!("unbounded tool loop exits through a result")
}

pub(crate) fn decode_tool_arguments(raw: Option<&Value>, schema: &Value) -> Result<Value, String> {
    let required = schema["required"].as_array().map_or(&[][..], Vec::as_slice);
    let value = match raw {
        Some(Value::String(raw)) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|_| "Invalid tool arguments; send a JSON object".to_owned())?,
        Some(Value::Null) | None if required.is_empty() => json!({}),
        Some(Value::String(raw)) if raw.trim().is_empty() && required.is_empty() => json!({}),
        Some(value) => value.clone(),
        None => json!({}),
    };
    let fields = value
        .as_object()
        .ok_or_else(|| "Invalid tool arguments; send a JSON object".to_owned())?;
    let missing: Vec<_> = required
        .iter()
        .filter_map(Value::as_str)
        .filter(|key| !fields.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Missing required tool arguments: {}",
            missing.join(", ")
        ));
    }
    for (name, argument) in fields {
        let Some(property) = schema["properties"].get(name) else {
            if schema["additionalProperties"] == false {
                return Err(format!(
                    "Unexpected tool argument {name}. Check the tool schema."
                ));
            }
            continue;
        };
        let valid_type = |kind: &str| match kind {
            "string" => argument.is_string(),
            "object" => argument.is_object(),
            "boolean" => argument.is_boolean(),
            "array" => argument.is_array(),
            "integer" => argument.is_i64() || argument.is_u64(),
            "number" => argument.is_number(),
            "null" => argument.is_null(),
            _ => true,
        };
        let valid = match &property["type"] {
            Value::String(kind) => valid_type(kind),
            Value::Array(types) => types.iter().filter_map(Value::as_str).any(valid_type),
            _ => true,
        };
        if !valid {
            return Err(format!(
                "Invalid argument {name}. Expected {}.",
                property["type"]
            ));
        }
        if let Some(choices) = property["enum"].as_array()
            && !choices.contains(argument)
        {
            return Err(format!(
                "Invalid argument {name}. Choose an allowed value from the tool schema."
            ));
        }
    }
    Ok(value)
}

fn tool_image(protocol: Protocol, responses: bool, image: &Value) -> Value {
    let mime = image["mime_type"].as_str().unwrap_or_default();
    let data = image["data"].as_str().unwrap_or_default();
    if protocol == Protocol::Gemini {
        json!({"inlineData": {"mimeType": mime, "data": data}})
    } else if protocol.uses_ollama() {
        json!({"role": "user", "content": "Image loaded by read_image.", "images": [data]})
    } else {
        let url = format!("data:{mime};base64,{data}");
        if responses {
            json!({"type": "message", "role": "user", "content": [{"type": "input_image", "image_url": url}]})
        } else {
            json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": url}}]})
        }
    }
}

fn copilot_capi(config: Option<&crate::config::Config>, model: &str, fast: bool) -> Value {
    let capi = config.map(|config| &config.setting("providers")["copilot"]["capi"]);
    let mut options = serde_json::Map::new();
    if let Some(enabled) = capi.and_then(|value| value["enable_web_socket_responses"].as_bool()) {
        options.insert("enableWebSocketResponses".into(), json!(enabled));
    }
    if fast {
        options.insert("autoTier".into(), json!("fast"));
    } else {
        if model == "auto"
            && let Some(tier) = capi
                .and_then(|value| value["auto_tier"].as_str())
                .filter(|tier| matches!(*tier, "efficiency" | "balance" | "intelligence"))
        {
            options.insert("autoTier".into(), json!(tier));
        }
        if matches!(model, "auto" | "fusion")
            && let Some(tier) = capi
                .and_then(|value| value["fusion_tier"].as_str())
                .filter(|tier| matches!(*tier, "standard" | "high" | "max"))
        {
            options.insert("fusionTier".into(), json!(tier));
        }
    }
    json!(options)
}

fn chat_messages(messages: &[TranscriptMessage]) -> Vec<TranscriptMessage> {
    let (latest, history) = messages
        .split_last()
        .expect("the current prompt is present");
    let mut chat = Vec::<TranscriptMessage>::new();
    let mut pending = None;
    let mut summaries = Vec::new();
    let mut shell = Vec::new();
    let attach_shell = |mut user: TranscriptMessage, shell: &mut Vec<&str>| {
        if !shell.is_empty() {
            user.content = format!("{}\n\n{}", shell.join("\n\n"), user.content);
            shell.clear();
        }
        user
    };

    // Skip unanswered prompts while preserving user-run commands as context.
    for message in history {
        if message.role == "system" {
            summaries.push(message.content.as_str());
        } else if message.role == "user" {
            if crate::user_shell::saved_command(&message.content).is_some() {
                shell.push(message.content.as_str());
            } else {
                pending = Some(message.to_owned());
            }
        } else if let Some(user) = pending.take() {
            chat.push(attach_shell(user, &mut shell));
            chat.push(message.to_owned());
        } else if let Some(previous) = chat.last_mut() {
            previous.content.push_str("\n\n");
            previous.content.push_str(&message.content);
        }
    }
    if !summaries.is_empty() {
        chat.splice(
            0..0,
            [
                TranscriptMessage {
                    role: "user",
                    content: format!("Earlier conversation summary:\n{}", summaries.join("\n\n")),
                },
                TranscriptMessage {
                    role: "assistant",
                    content: "I’ll use the summary as background for your next request.".to_owned(),
                },
            ],
        );
    }
    if !chat.is_empty() {
        chat.insert(
            0,
            TranscriptMessage {
                role: "system",
                content: "Answer the latest request using relevant history.".to_owned(),
            },
        );
    }
    chat.push(attach_shell(latest.to_owned(), &mut shell));
    chat
}

#[cfg(test)]
fn read_provider_stream(
    reader: impl io::BufRead,
    protocol: Protocol,
    on_text: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<StreamEnd> {
    let responses = matches!(protocol, Protocol::Xai | Protocol::ChatGptPlan);
    read_provider_stream_with_shape(reader, protocol, responses, on_text)
}
