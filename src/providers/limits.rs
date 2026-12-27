//! Optional, read-only probes against the selected provider. Unknown fields
//! stay unknown. A context ceiling is not necessarily a reply or prompt limit.
use super::{
    Cancellation, Protocol,
    http::{
        authenticated, buffered, parse_response_for, percent_encode, provider_curl, redact_error,
    },
    metadata::{ModelMetadata, PROMPT_PROBE_TIMEOUT, cached_metadata},
    official_endpoint,
    ollama::context_limit,
    openrouter::openrouter_catalog,
};
use serde_json::{Value, json};
use std::io;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct ModelLimits {
    pub context: Option<u32>,
    pub input: Option<u32>,
    pub output: Option<u32>,
    pub vision: Option<bool>,
    pub tools: Option<bool>,
    pub parallel: Option<bool>,
}

fn tokens(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|n| *n != 0)
}

fn any(value: &Value, fields: &[&str]) -> Option<u32> {
    fields.iter().find_map(|&key| tokens(&value[key]))
}

fn contains(list: &Value, feature: &str) -> Option<bool> {
    let list = list.as_array().filter(|list| !list.is_empty())?;
    Some(list.iter().any(|entry| entry == feature))
}

fn supports(value: &Value) -> Option<bool> {
    value["supports_tools"]
        .as_bool()
        .or_else(|| contains(&value["supported_parameters"], "tools"))
}

pub(super) fn model_entry<'a>(catalog: &'a Value, model: &str) -> Option<&'a Value> {
    if catalog["data"].is_object() {
        return Some(&catalog["data"]);
    }
    let rows = catalog["data"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .or_else(|| catalog["models"].as_array());
    let Some(rows) = rows else {
        return Some(catalog);
    };
    rows.iter().rev().find(|row| {
        row["id"] == model
            || row["slug"] == model
            || row["name"] == model
            || row["name"]
                .as_str()
                .and_then(|id| id.strip_prefix("models/"))
                == Some(model)
            || contains(&row["aliases"], model) == Some(true)
    })
}

pub(crate) fn from_catalog(protocol: Protocol, model: &str, catalog: &Value) -> ModelLimits {
    let (model, route) = match protocol {
        Protocol::HuggingFace => model.split_once(':').unwrap_or((model, "")),
        Protocol::OpenRouter => (
            model
                .strip_suffix(":nitro")
                .or_else(|| model.strip_suffix(":floor"))
                .unwrap_or(model),
            "",
        ),
        Protocol::Gemini => (model.strip_prefix("models/").unwrap_or(model), ""),
        _ => (model, ""),
    };
    let Some(row) = model_entry(catalog, model) else {
        return ModelLimits::default();
    };
    let mut limits = ModelLimits {
        context: any(
            row,
            &[
                "context_length",
                "context_window",
                "max_context_length",
                "max_context_window",
                "max_model_len",
                "context_size",
                "max_context_tokens",
            ],
        ),
        input: any(
            row,
            &["inputTokenLimit", "max_input_tokens", "max_prompt_tokens"],
        ),
        output: any(
            row,
            &[
                "outputTokenLimit",
                "max_output_tokens",
                "max_completion_tokens",
            ],
        ),
        vision: contains(&row["architecture"]["input_modalities"], "image")
            .or_else(|| contains(&row["input_modalities"], "image"))
            .or_else(|| row["supports_vision"].as_bool()),
        tools: supports(row),
        parallel: row["supports_parallel_tool_calls"]
            .as_bool()
            .or_else(|| contains(&row["supported_parameters"], "parallel_tool_calls")),
    };
    match protocol {
        Protocol::Ollama | Protocol::OllamaCloud => {
            limits.context = context_limit(row).or(limits.context);
            limits.vision = contains(&row["capabilities"], "vision").or(limits.vision);
            limits.tools = contains(&row["capabilities"], "tools").or(limits.tools);
        }
        Protocol::Gemini => limits.context = limits.context.or(limits.input),
        Protocol::Anthropic | Protocol::CustomAnthropic => {
            limits.context = limits.context.or(limits.input);
            limits.output = limits.output.or_else(|| tokens(&row["max_tokens"]));
            limits.vision = row["capabilities"]["image_input"]["supported"]
                .as_bool()
                .or(limits.vision);
        }
        Protocol::ChatGptPlan => {
            if let Some(window) = limits.context
                && let Some(percent @ 1..=100) = row["effective_context_window_percent"].as_u64()
            {
                let cap = (u64::from(window) * percent / 100) as u32;
                limits.input = Some(limits.input.unwrap_or(cap).min(cap));
            }
        }
        Protocol::OpenRouter => {
            let top = &row["top_provider"];
            if let Some(cap) = tokens(&top["context_length"]) {
                limits.context = Some(limits.context.unwrap_or(cap).min(cap));
            }
            limits.output = tokens(&top["max_completion_tokens"]).or(limits.output);
        }
        Protocol::HuggingFace => {
            // Dynamic routing can change provider on failure. Size to known
            // live capacities, and honor a route explicitly pinned by name.
            let routes: Vec<_> = row["providers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|provider| {
                    provider["status"] != "error"
                        && (matches!(route, "" | "fastest" | "cheapest" | "preferred")
                            || provider["provider"] == route)
                })
                .collect();
            let minimum = |key: &str| routes.iter().filter_map(|row| tokens(&row[key])).min();
            limits.context = minimum("context_length").or(limits.context);
            limits.output = minimum("max_completion_tokens").or(limits.output);
            if !routes.is_empty()
                && routes.iter().all(|route| {
                    contains(&route["supported_parameters"], "parallel_tool_calls") == Some(true)
                })
            {
                limits.parallel = Some(true);
            }
            limits.tools = if routes.iter().any(|row| supports(row) == Some(true)) {
                Some(true)
            } else if !routes.is_empty() && routes.iter().all(|row| supports(row) == Some(false)) {
                Some(false)
            } else {
                limits.tools
            };
        }
        Protocol::Copilot => {
            let caps = &row["capabilities"];
            let limits_row = &caps["limits"];
            limits.context = tokens(&limits_row["maxContextWindowTokens"]).or(limits.context);
            limits.input = tokens(&limits_row["maxPromptTokens"]).or(limits.input);
            limits.output = tokens(&limits_row["maxOutputTokens"]).or(limits.output);
            limits.vision = caps["supports"]["vision"].as_bool().or(limits.vision);
            limits.tools = caps["supports"]["toolCalling"].as_bool().or(limits.tools);
        }
        _ => {}
    }
    limits.context = limits.context.or(limits.input);
    limits
}

pub(super) fn get(
    protocol: Protocol,
    endpoint: &str,
    key: Option<&str>,
    cancellation: Option<&Cancellation>,
    timeout: Duration,
) -> io::Result<Value> {
    if timeout < Duration::from_millis(1) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Model lookup timed out",
        ));
    }
    let mut command = provider_curl(protocol, endpoint, Some(timeout));
    let input = authenticated(&mut command, protocol, key, None)?;
    let stdout = buffered(command, input, cancellation)?;
    parse_response_for(&stdout, protocol.label()).map_err(|error| redact_error(error, key))
}

pub(super) fn ollama_show(
    protocol: Protocol,
    base_url: Option<&str>,
    model: &str,
    timeout: Duration,
    key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<ModelLimits> {
    let info = ollama_info(protocol, base_url, model, timeout, key, cancellation)?;
    Ok(from_catalog(protocol, model, &info))
}

pub(super) fn ollama_info(
    protocol: Protocol,
    base_url: Option<&str>,
    model: &str,
    timeout: Duration,
    key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<std::sync::Arc<Value>> {
    static SHOW: ModelMetadata<std::sync::Arc<Value>> = std::sync::Mutex::new(Vec::new());
    let endpoint = protocol.url(base_url, "/api/show")?;
    cached_metadata(&SHOW, &endpoint, model, key, || {
        let request = json!({"model": model}).to_string();
        let mut command = provider_curl(protocol, &endpoint, Some(timeout));
        let input = authenticated(&mut command, protocol, key, Some(&request))?;
        if input.is_none() {
            command.args([
                "--header",
                "Content-Type: application/json",
                "--data-raw",
                &request,
            ]);
        }
        let stdout = buffered(command, input, cancellation)?;
        let value = parse_response_for(&stdout, protocol.label())
            .map_err(|error| redact_error(error, key))?;
        Ok(std::sync::Arc::new(value))
    })
}

fn loaded_context(response: &Value, model: &str) -> Option<u32> {
    let name = model.strip_suffix(":latest").unwrap_or(model);
    response["models"].as_array()?.iter().find_map(|entry| {
        let loaded = entry["name"].as_str().or_else(|| entry["model"].as_str())?;
        (loaded.strip_suffix(":latest").unwrap_or(loaded) == name)
            .then(|| tokens(&entry["context_length"]))?
    })
}

pub(super) fn cached_catalog(
    protocol: Protocol,
    base_url: Option<&str>,
    key: Option<&str>,
    timeout: Duration,
    cancellation: Option<&Cancellation>,
) -> io::Result<std::sync::Arc<Value>> {
    static CATALOG: ModelMetadata<std::sync::Arc<Value>> = std::sync::Mutex::new(Vec::new());
    let endpoint = protocol.url(base_url, "/models")?;
    cached_metadata(&CATALOG, &endpoint, protocol.key(), key, || {
        get(protocol, &endpoint, key, cancellation, timeout).map(std::sync::Arc::new)
    })
}

pub(super) fn probe_path(protocol: Protocol, model: &str) -> Option<String> {
    match protocol {
        Protocol::Gemini | Protocol::Anthropic => {
            let model = model.strip_prefix("models/").unwrap_or(model);
            (!matches!(model, "" | "." | ".."))
                .then(|| format!("/models/{}", percent_encode(model)))
        }
        Protocol::HuggingFace => {
            let id = model.split_once(':').map_or(model, |(id, _)| id);
            if id
                .split('/')
                .any(|segment| matches!(segment, "" | "." | ".."))
            {
                return None;
            }
            Some(format!(
                "/models/{}",
                id.split('/')
                    .map(percent_encode)
                    .collect::<Vec<_>>()
                    .join("/")
            ))
        }
        Protocol::Xai => Some("/language-models".to_owned()),
        _ => Some("/models".to_owned()),
    }
}

fn probe_budget(protocol: Protocol, turn_timeout: Option<u32>) -> Duration {
    // The HF detail endpoint aggregates provider routes. A cold response can
    // take more than a second even when generation is healthy. Keep discovery
    // optional and leave most of any explicit turn deadline for generation.
    let ceiling = if protocol == Protocol::HuggingFace {
        Duration::from_secs(4)
    } else {
        PROMPT_PROBE_TIMEOUT
    };
    turn_timeout.map_or(ceiling, |seconds| {
        ceiling.min(Duration::from_secs(seconds.into()) / 4)
    })
}

static LIMITS: ModelMetadata<ModelLimits> = std::sync::Mutex::new(Vec::new());

// Cache only each provider's last numeric limits and capability flags.
// A short-lived, opaque scope separates routed models and accounts. No key,
// model ID, URLs, pricing, request content or catalog JSON is persisted.
fn limits_cache(
    protocol: Protocol,
    endpoint: &str,
    model: &str,
    key: Option<&str>,
) -> Option<(std::path::PathBuf, String)> {
    let file = match protocol {
        Protocol::HuggingFace if official_endpoint(Some(endpoint), "router.huggingface.co") => {
            "hf-model-limits.json"
        }
        Protocol::ChatGptPlan
            if key.is_some() && official_endpoint(Some(endpoint), "api.openai.com") =>
        {
            "chatgpt-model-limits.json"
        }
        _ => return None,
    };
    let scope = crate::identity::key(&serde_json::to_vec(&(endpoint, model, key)).ok()?);
    Some((crate::sessions::data_dir().ok()?.join(file), scope))
}

fn read_recent(path: &std::path::Path, scope: &str) -> Option<ModelLimits> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file()
        || meta.len() > 1024
        || meta.modified().ok()?.elapsed().ok()? >= super::metadata::METADATA_TTL
    {
        return None;
    }
    let (saved, limits): (String, ModelLimits) =
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (saved == scope && limits.context.is_some_and(|n| n > 0) && limits.output != Some(0))
        .then_some(limits)
}

fn save_recent(path: &std::path::Path, scope: &str, limits: ModelLimits) {
    if limits.context.is_some()
        && let Ok(data) = serde_json::to_vec(&(scope, limits))
    {
        let _ = crate::storage::replace(path, &data, || Ok(()));
    }
}

// Reuse a model listing from the picker without another preflight request.
pub(super) fn remember(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: &str,
    catalog: &Value,
) {
    let limits = from_catalog(protocol, model, catalog);
    if limits.context.is_none()
        || protocol.uses_ollama()
        || matches!(protocol, Protocol::Copilot | Protocol::ChatGptPlan)
    {
        return;
    }
    let Some(path) = probe_path(protocol, model) else {
        return;
    };
    let Ok(endpoint) = protocol.url(base_url, &path) else {
        return;
    };
    let name = format!("{}:{model}", protocol.key());
    let _ = cached_metadata(&LIMITS, &endpoint, &name, api_key, || Ok(limits));
    if protocol == Protocol::HuggingFace
        && let Some((path, scope)) = limits_cache(protocol, &endpoint, model, api_key)
    {
        save_recent(&path, &scope, limits);
    }
}

pub(crate) fn model_limits(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: &str,
    turn_timeout: Option<u32>,
    cancellation: Option<&Cancellation>,
) -> ModelLimits {
    let start = Instant::now();
    let budget = probe_budget(protocol, turn_timeout);
    if budget.is_zero() {
        return ModelLimits::default();
    }
    let remaining = || budget.saturating_sub(start.elapsed());
    if protocol == Protocol::Copilot {
        return crate::providers::copilot::cached_limits(model).unwrap_or_default();
    }
    if protocol == Protocol::OpenAi && official_endpoint(base_url, "api.openai.com") {
        // The API key catalog has just IDs and ownership.
        return ModelLimits::default();
    }
    if protocol.uses_ollama() {
        let mut limits = ollama_show(
            protocol,
            base_url,
            model,
            remaining(),
            api_key,
            cancellation,
        )
        .unwrap_or_default();
        if protocol == Protocol::Ollama
            && limits.context.is_none()
            && let Ok(endpoint) = protocol.url(base_url, "/api/ps")
            && let Ok(response) = get(protocol, &endpoint, api_key, cancellation, remaining())
        {
            limits.input = loaded_context(&response, model);
        }
        return limits;
    }
    let plan_key = if protocol == Protocol::ChatGptPlan {
        let Ok(key) = super::chatgpt::access_token(cancellation, remaining()) else {
            return ModelLimits::default();
        };
        Some(key)
    } else {
        None
    };
    let api_key = plan_key.as_deref().or(api_key);
    let Some(path) = probe_path(protocol, model) else {
        return ModelLimits::default();
    };
    let Ok(endpoint) = protocol.url(base_url, &path) else {
        return ModelLimits::default();
    };
    let key = format!("{}:{model}", protocol.key());
    let disk = limits_cache(protocol, &endpoint, model, api_key);
    if let Some((path, scope)) = &disk
        && let Some(limits) = read_recent(path, scope)
    {
        return limits;
    }
    cached_metadata(&LIMITS, &endpoint, &key, api_key, || {
        let limits = match protocol {
            Protocol::OpenRouter => from_catalog(
                protocol,
                model,
                openrouter_catalog(base_url, api_key, cancellation, remaining())?.as_ref(),
            ),
            Protocol::ChatGptPlan | Protocol::DeepSeek => from_catalog(
                protocol,
                model,
                cached_catalog(protocol, base_url, api_key, remaining(), cancellation)?.as_ref(),
            ),
            _ => from_catalog(
                protocol,
                model,
                &get(protocol, &endpoint, api_key, cancellation, remaining())?,
            ),
        };
        if let Some((path, scope)) = &disk {
            save_recent(path, scope, limits);
        }
        Ok(limits)
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chatgpt_limits_require_the_same_model_and_credential() {
        let scope = |model, key| {
            limits_cache(
                Protocol::ChatGptPlan,
                "https://api.openai.com/v1/models",
                model,
                key,
            )
            .map(|(_, scope)| scope)
        };
        assert!(scope("a", None).is_none());
        let first = scope("a", Some("account-one")).unwrap();
        assert_ne!(scope("a", Some("account-two")).unwrap(), first);
        assert_ne!(scope("b", Some("account-one")).unwrap(), first);
        assert!(
            limits_cache(
                Protocol::ChatGptPlan,
                "https://custom.invalid/models",
                "a",
                Some("account-one")
            )
            .is_none()
        );
    }

    #[test]
    fn recent_limits_are_scoped_bounded_and_expire() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let limits = ModelLimits {
            context: Some(1_048_576),
            ..Default::default()
        };
        save_recent(&path, "a", limits);
        assert_eq!(read_recent(&path, "a"), Some(limits));
        assert_eq!(read_recent(&path, "b"), None);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        assert_eq!(read_recent(&path, "a"), None);
        std::fs::write(&path, "invalid").unwrap();
        assert_eq!(read_recent(&path, "a"), None);
        std::fs::remove_file(path).unwrap();
        assert!(
            limits_cache(
                Protocol::HuggingFace,
                "https://custom.invalid/models",
                "x",
                None
            )
            .is_none()
        );
    }

    #[test]
    fn discovery_reserves_time_for_the_turn() {
        assert_eq!(
            probe_budget(Protocol::HuggingFace, None),
            Duration::from_secs(4)
        );
        assert_eq!(
            probe_budget(Protocol::HuggingFace, Some(8)),
            Duration::from_secs(2)
        );
        assert_eq!(
            probe_budget(Protocol::Ollama, Some(60)),
            PROMPT_PROBE_TIMEOUT
        );
        assert_eq!(
            probe_budget(Protocol::OpenRouter, Some(1)),
            Duration::from_millis(250)
        );
        assert!(probe_budget(Protocol::HuggingFace, Some(0)).is_zero());
    }

    #[test]
    fn hosted_model_respects_named_and_dynamic_routes() {
        let catalog = json!({"data":[{"id":"owner/model", "architecture":{"input_modalities":["image","text"]},
        "providers":[
            {"status":"error","context_length":64},
            {"status":"live","provider":"large","context_length":1048576,"max_completion_tokens":262144,"supports_tools":true},
            {"status":"live","provider":"small","context_length":131072,"max_completion_tokens":8192,"supports_tools":false}
        ]}]});
        let pinned = from_catalog(Protocol::HuggingFace, "owner/model:large", &catalog);
        assert_eq!(pinned.context, Some(1_048_576));
        assert_eq!(pinned.output, Some(262_144));
        assert_eq!(pinned.vision, Some(true));
        assert_eq!(pinned.tools, Some(true));
        let dynamic = from_catalog(Protocol::HuggingFace, "owner/model:fastest", &catalog);
        assert_eq!(dynamic.context, Some(131_072));
        assert_eq!(dynamic.output, Some(8192));
        assert_eq!(dynamic.tools, Some(true));
        assert_eq!(
            from_catalog(Protocol::HuggingFace, "owner/model:missing", &catalog).context,
            None
        );
        assert_eq!(
            probe_path(Protocol::HuggingFace, "owner/model:fastest").as_deref(),
            Some("/models/owner/model")
        );
        assert_eq!(probe_path(Protocol::HuggingFace, "../other"), None);
    }

    #[test]
    fn protocol_specific_limits_and_aliases() {
        let gemini = from_catalog(
            Protocol::Gemini,
            "models/demo",
            &json!({"models":[
            {"name":"models/demo","inputTokenLimit":1048576,"outputTokenLimit":8192}]}),
        );
        assert_eq!(gemini.input, Some(1_048_576));
        assert_eq!(gemini.output, Some(8192));
        let plan = from_catalog(
            Protocol::ChatGptPlan,
            "demo",
            &json!({"models":[
            {"slug":"demo","context_window":400000,"effective_context_window_percent":95}]}),
        );
        assert_eq!(plan.input, Some(380_000));
        let claude = from_catalog(
            Protocol::Anthropic,
            "demo",
            &json!({"max_input_tokens":200000,"max_tokens":8000}),
        );
        assert_eq!(claude.context, Some(200_000));
        assert_eq!(claude.output, Some(8000));
        let routed = from_catalog(
            Protocol::OpenRouter,
            "demo:nitro",
            &json!({"data":[
            {"id":"demo","context_length":400000,"top_provider":{"context_length":200000,"max_completion_tokens":1234}}]}),
        );
        assert_eq!(routed.context, Some(200_000));
        assert_eq!(routed.output, Some(1234));
        let local = from_catalog(
            Protocol::Ollama,
            "demo",
            &json!({"capabilities":["vision","completion"],"model_info":{"demo.context_length":32768}}),
        );
        assert_eq!(local.context, Some(32_768));
        assert_eq!(local.vision, Some(true));
        assert_eq!(local.tools, Some(false));
        assert_eq!(
            loaded_context(
                &json!({"models":[{"name":"demo:latest","context_length":4096}]}),
                "demo"
            ),
            Some(4096)
        );
        assert_eq!(
            loaded_context(
                &json!({"models":[{"name":"demo:latest","context_length":4096}]}),
                "demo:other"
            ),
            None
        );
    }
}
