//! Initial provider envelopes and stable tool declarations. Building the
//! payload does no I/O. Only the history and output budget change in a turn.
use super::{
    FastTier, PromptOptions, Protocol, TranscriptMessage, http::RequestEncoding, official_endpoint,
    percent_encode, tool_wire,
};
use serde_json::{Value, json};
use std::io;

pub(super) struct Target {
    pub(super) wire: tool_wire::Wire,
    pub(super) url: String,
    pub(super) encoding: Option<RequestEncoding>,
    pub(super) anthropic_beta: bool,
}

pub(super) fn build(
    base_url: Option<&str>,
    model: &str,
    mut history: Vec<TranscriptMessage>,
    options: PromptOptions<'_>,
    fast: Option<FastTier>,
) -> io::Result<(Value, Target)> {
    let protocol = options.protocol;
    let config = options.config;
    let responses_selected = config
        .is_some_and(|config| config.setting("providers")[protocol.key()]["api"] == "responses");
    let openai_responses =
        responses_selected && matches!(protocol, Protocol::OpenAi | Protocol::CustomOpenAi);
    let perplexity_agent = responses_selected && protocol == Protocol::Perplexity;
    if perplexity_agent && model.starts_with("sonar") && !model.contains('/') {
        return Err(io::Error::other(
            "The Perplexity Agent API needs a provider-qualified model. Select a supported provider/model ID or use the legacy Sonar endpoint.",
        ));
    }
    let reply_limit = options.limits.output.unwrap_or(u32::MAX);
    let explicit_reply = options.max_tokens.map(|n| n.min(reply_limit));
    let default_reply = explicit_reply.unwrap_or(16_384.min(reply_limit));
    let responses = openai_responses
        || perplexity_agent
        || matches!(protocol, Protocol::Xai | Protocol::ChatGptPlan);
    let system = if (protocol.uses_anthropic() || responses || protocol == Protocol::Gemini)
        && history
            .first()
            .is_some_and(|message| message.role == "system")
    {
        Some(history.remove(0).content)
    } else {
        None
    };
    let mut body = if responses {
        let input: Vec<_> = history.iter().map(|message| json!({
            "type": "message",
            "role": message.role,
            "content": [{
                "type": if message.role == "assistant" { "output_text" } else { "input_text" },
                "text": message.content,
            }],
        })).collect();
        let mut body = json!({
            "model": model, "input": input, "stream": true, "store": false,
        });
        if protocol == Protocol::ChatGptPlan || openai_responses {
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
        if let Some(system) = system {
            body["instructions"] = json!(system);
        }
        body
    } else if protocol == Protocol::Gemini {
        let contents: Vec<_> = history
            .iter()
            .map(|message| {
                json!({
                    "role": if message.role == "assistant" { "model" } else { "user" },
                    "parts": [{"text": message.content}],
                })
            })
            .collect();
        let mut body = json!({
            "contents": contents,
        });
        if let Some(system) = system {
            body["systemInstruction"] = json!({"parts": [{"text": system}]});
        }
        body
    } else {
        let mut body = json!({"model": model, "messages": history, "stream": true});
        if protocol.uses_anthropic() {
            let cache = protocol == Protocol::CustomAnthropic
                || official_endpoint(base_url, "api.anthropic.com");
            if cache && options.response_tools.is_some() {
                // A moving breakpoint covers the growing message prefix.
                // Keep the explicit system boundary stable across turns.
                body["cache_control"] = json!({"type":"ephemeral"});
            }
            if let Some(system) = system {
                body["system"] = if cache && (options.response_tools.is_some() || history.len() > 1)
                {
                    json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}])
                } else {
                    json!(system)
                };
            }
        } else if matches!(
            protocol,
            Protocol::OpenAi
                | Protocol::CustomOpenAi
                | Protocol::DeepSeek
                | Protocol::Alibaba
                | Protocol::Kimi
                | Protocol::HuggingFace
                | Protocol::OpenRouter
        ) {
            body["stream_options"] = json!({"include_usage": true});
        }
        body
    };
    // ChatGPT always uses CHATGPT_RESOURCE regardless of the configured URL.
    let official = protocol == Protocol::ChatGptPlan
        || (protocol == Protocol::OpenAi && official_endpoint(base_url, "api.openai.com"));
    if (official || protocol == Protocol::CustomOpenAi)
        && let Some(id) = options
            .session_id
            .and_then(|id| uuid::Uuid::try_parse(id).ok())
    {
        body["prompt_cache_key"] = json!(id.to_string());
        if protocol == Protocol::ChatGptPlan
            && options.response_tools.is_some()
            && std::env::var_os("EIRENE_CHATGPT_CACHE_BREAKPOINT").is_some_and(|s| s == "1")
        {
            super::chatgpt::mark_tool_prompt(&mut body, model);
        }
    }
    if protocol == Protocol::DeepSeek {
        if let Some(messages) = body["messages"].as_array_mut() {
            for message in messages
                .iter_mut()
                .filter(|message| message["role"] == "assistant")
            {
                message["reasoning_content"] = json!("");
            }
        }
        if let Some(effort) = options.deepseek_effort {
            if let Some(level) = effort.request_value() {
                body["thinking"] = json!({"type": "enabled"});
                body["reasoning_effort"] = json!(level);
            } else {
                body["thinking"] = json!({"type": "disabled"});
            }
        }
    }
    if let Some(context_tokens) = options.context_tokens {
        body["options"]["num_ctx"] = json!(context_tokens);
    }
    if let (Protocol::Ollama, Some(think)) = (protocol, options.think) {
        body["think"] = json!(think);
    }
    if let Some(effort) = options
        .effort_override
        .or_else(|| config.and_then(|c| c.reasoning_effort(protocol, model)))
    {
        if protocol == Protocol::Ollama && effort == "default" {
            body.as_object_mut().unwrap().remove("think");
        }
        super::reasoning::apply(&mut body, protocol, model, effort, responses, default_reply);
    }
    // Qwen4 adds a moving cache breakpoint at the end of the input.
    if protocol == Protocol::Alibaba && model.starts_with("qwen4-") {
        body["prompt_cache_options"] = json!({"mode":"implicit"});
    }
    // Keep prior reasoning in the cached prefix across GLM tool calls.
    if protocol.preserves_glm_thinking(model) && body["thinking"]["type"] != "disabled" {
        body["thinking"] = json!({"type":"enabled", "clear_thinking":false});
    }
    if protocol == Protocol::Ollama && options.response_tools.is_some() {
        // The local server otherwise drops the oldest messages when the
        // prompt overflows. Preserve intent and let ActiveHistory recover.
        body["truncate"] = json!(false);
    }
    match &fast {
        Some(FastTier::Anthropic { .. }) => body["speed"] = json!("fast"),
        Some(FastTier::Priority(tier)) => body["service_tier"] = json!(tier),
        Some(FastTier::OpenRouterLatency) => body["provider"]["sort"] = json!("latency"),
        _ => {}
    }
    if protocol == Protocol::OpenRouter {
        if let Some(id) = options
            .session_id
            .filter(|id| !id.is_empty() && id.len() <= 128)
        {
            let suffix = if fast == Some(FastTier::OpenRouterLatency) {
                "-fast"
            } else {
                ""
            };
            if id.len() + suffix.len() <= 128 {
                body["session_id"] = json!(format!("{id}{suffix}"));
            }
        }
        if model.starts_with("anthropic/claude") {
            body["cache_control"] = json!({"type": "ephemeral"});
        }
    }
    let gemini_path;
    let path = match protocol {
        provider if provider.uses_ollama() => "/api/chat",
        provider if provider.uses_anthropic() => "/messages",
        Protocol::Gemini => {
            let model = model.strip_prefix("models/").unwrap_or(model);
            gemini_path = format!(
                "/models/{}:streamGenerateContent?alt=sse",
                percent_encode(model)
            );
            &gemini_path
        }
        _ if perplexity_agent
            && !base_url.is_some_and(|url| url.trim_end_matches('/').ends_with("/v1")) =>
        {
            "/v1/responses"
        }
        _ if responses => "/responses",
        _ => "/chat/completions",
    };
    let url = protocol.url(base_url, path)?;
    let wire = tool_wire::Wire {
        protocol,
        responses,
    };
    if let Some(tools) = options.response_tools {
        let strict = official;
        wire.declare(&mut body, tools.specs, strict);
        if !protocol.uses_anthropic()
            && !protocol.uses_ollama()
            && protocol != Protocol::Gemini
            && !perplexity_agent
            && options.limits.parallel.unwrap_or(strict)
        {
            body["parallel_tool_calls"] = json!(true);
        }
    }

    if responses
        || protocol.uses_anthropic()
        || matches!(protocol, Protocol::Gemini | Protocol::DeepSeek)
        || explicit_reply.is_some()
    {
        set_reply_cap(&mut body, wire, u64::from(default_reply));
    }
    let encoding = RequestEncoding::select(protocol, &url, config);
    let anthropic_beta = matches!(fast, Some(FastTier::Anthropic { beta: true }));
    Ok((
        body,
        Target {
            wire,
            url,
            encoding,
            anthropic_beta,
        },
    ))
}

pub(super) fn set_reply_cap(body: &mut Value, wire: tool_wire::Wire, remaining: u64) {
    let tool_wire::Wire {
        protocol,
        responses,
    } = wire;
    if protocol == Protocol::ChatGptPlan {
        // Subscription Responses rejects a configurable maximum output.
    } else if protocol == Protocol::Gemini {
        body["generationConfig"]["maxOutputTokens"] = json!(remaining);
    } else if protocol.uses_ollama() {
        body["options"]["num_predict"] = json!(remaining);
    } else if responses {
        body["max_output_tokens"] = json!(remaining);
    } else if protocol == Protocol::OpenAi {
        body["max_completion_tokens"] = json!(remaining);
    } else {
        body["max_tokens"] = json!(remaining.min(if protocol == Protocol::DeepSeek {
            393_216
        } else {
            u64::MAX
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chatgpt_session_key_is_stable_and_background_effort_is_model_specific() {
        let id = uuid::Uuid::new_v4().to_string();
        let catalog = json!({"models":[{"slug":"fixture","supported_reasoning_levels":[
            {"effort":"high"}, "low", {"effort":"minimal"}
        ]}]});
        let effort = super::super::chatgpt::lowest_effort(&catalog, "fixture");
        assert_eq!(effort, "minimal");
        assert_eq!(
            super::super::chatgpt::lowest_effort(&catalog, "unknown"),
            "default"
        );
        let body = |protocol, base, effort_override| {
            build(
                base,
                "fixture",
                vec![],
                PromptOptions {
                    protocol,
                    session_id: Some(&id),
                    effort_override,
                    ..Default::default()
                },
                None,
            )
            .unwrap()
            .0
        };
        for base in [None, Some("https://chatgpt.com/backend-api/codex")] {
            let main = body(Protocol::ChatGptPlan, base, None);
            assert_eq!(main["prompt_cache_key"], id);
            assert!(main.get("reasoning").is_none());
        }
        let custom = body(
            Protocol::CustomOpenAi,
            Some("https://example.org"),
            Some("high"),
        );
        assert_eq!(custom["prompt_cache_key"], id);
        assert_eq!(custom["stream_options"]["include_usage"], true);
        assert_eq!(custom["reasoning_effort"], "high");
        let background = body(Protocol::ChatGptPlan, None, Some(effort));
        assert_eq!(background["reasoning"]["effort"], "minimal");
        assert!(
            body(Protocol::OpenAi, Some("https://example.org"), None)
                .get("prompt_cache_key")
                .is_none()
        );
    }
}
