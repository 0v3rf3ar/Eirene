//! Translate model capabilities into picker choices and native request fields.
//! A model that emits reasoning does not necessarily allow adjusting it.
use super::{Cancellation, Protocol, ReasoningOption, limits};
use serde_json::{Value, json};
use std::{io, time::Duration};

pub(crate) fn valid(provider: Protocol, level: &str) -> bool {
    // ChatGPT and Ollama advertise model-specific effort IDs that can change independently of Eirene.
    if provider == Protocol::ChatGptPlan || provider.uses_ollama() {
        return !level.is_empty()
            && level
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    }
    matches!(level, "default" | "on" | "off") || super::is_standard_reasoning_effort(level)
}

pub(crate) fn load(
    provider: Protocol,
    base: Option<&str>,
    key: Option<&str>,
    model: &str,
    catalog: Option<Value>,
    cancel: Option<&Cancellation>,
) -> io::Result<Vec<ReasoningOption>> {
    let timeout = Duration::from_secs(4);
    let mut listing = catalog;
    if provider.uses_ollama() {
        if let Ok(info) = limits::ollama_info(provider, base, model, timeout, key, cancel) {
            return Ok(choices(provider, model, &info));
        }
    } else if provider == Protocol::HuggingFace {
        let row = listing
            .as_ref()
            .and_then(|v| limits::model_entry(v, model.split(':').next()?));
        if row.is_none_or(|v| v["reasoning"].is_null() || v["providers"].is_null())
            && let Some(path) = limits::probe_path(provider, model)
            && let Ok(endpoint) = provider.url(base, &path)
            && let Ok(detail) = limits::get(provider, &endpoint, key, cancel, timeout)
        {
            listing = Some(detail);
        }
    } else if listing.is_none()
        && !matches!(
            provider,
            Protocol::OpenAi
                | Protocol::Alibaba
                | Protocol::MiniMax
                | Protocol::Zai
                | Protocol::ZaiCoding
                | Protocol::Kimi
                | Protocol::Perplexity
                | Protocol::Xai
        )
    {
        match super::discover_models(provider, base, key, cancel) {
            Ok((_, meta)) => listing = meta,
            Err(error) if matches!(provider, Protocol::DeepSeek | Protocol::ChatGptPlan) => {
                return Err(error);
            }
            Err(_) => {}
        }
    }
    if let Some(cancel) = cancel {
        cancel.check()?;
    }
    if let Some(catalog) = &listing {
        limits::remember(provider, base, key, model, catalog);
    }
    Ok(choices(
        provider,
        model,
        listing.as_ref().unwrap_or(&Value::Null),
    ))
}

const STANDARD: &[&str] = &["low", "medium", "high"];
const EXTENDED: &[&str] = &["low", "medium", "high", "xhigh"];
const TOGGLE: &[&str] = &["off", "on"];

fn fallback(provider: Protocol, model: &str, row: &Value) -> &'static [&'static str] {
    use Protocol::*;
    let id = model.strip_prefix("models/").unwrap_or(model);
    let name = id.rsplit('/').next().unwrap_or(id);
    let supports = |field: &str| {
        row["supported_parameters"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == field))
    };
    match provider {
        OpenRouter if supports("reasoning") || supports("reasoning_effort") => {
            &["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        }
        OpenAi | CustomOpenAi | OmniRoute | Perplexity
            if name.starts_with("gpt-")
                && !name.contains("chat")
                && !name.contains("image")
                && !name.contains("search")
                && !name.contains("realtime")
                && !name.contains("audio") =>
        {
            if name.starts_with("gpt-oss") {
                STANDARD
            } else if name.starts_with("gpt-5-pro") {
                &["high"]
            } else if name.contains("-pro") && name.starts_with("gpt-5.") {
                &["medium", "high", "xhigh"]
            } else if name.starts_with("gpt-6") || name.starts_with("gpt-5.6") {
                &["low", "medium", "high", "xhigh", "max"]
            } else if name.contains("codex") && name.starts_with("gpt-5") {
                if name.starts_with("gpt-5-codex")
                    || (name.starts_with("gpt-5.1") && !name.contains("max"))
                {
                    STANDARD
                } else {
                    EXTENDED
                }
            } else if name.starts_with("gpt-5.1") {
                &["none", "low", "medium", "high"]
            } else if name.starts_with("gpt-5.") {
                &["none", "low", "medium", "high", "xhigh"]
            } else if name == "gpt-5" || name.starts_with("gpt-5-") {
                &["minimal", "low", "medium", "high"]
            } else {
                &[]
            }
        }
        OpenAi | CustomOpenAi | OmniRoute | Perplexity
            if matches!(name, "o1" | "o3" | "o3-mini" | "o4-mini")
                || name.starts_with("o4-mini-")
                || name.starts_with("o3-20") =>
        {
            STANDARD
        }
        Gemini if name.starts_with("gemini-2.5-pro") => STANDARD,
        Gemini if name.starts_with("gemini-2.5-flash") => &["off", "low", "medium", "high"],
        Gemini if name.starts_with("gemini-3") && name.contains("flash") => {
            &["minimal", "low", "medium", "high"]
        }
        Gemini if name.starts_with("gemini-3-pro") => &["low", "high"],
        Gemini if name.starts_with("gemini-3.") && name.contains("pro") => STANDARD,
        Anthropic | CustomAnthropic if name.starts_with("claude-") => {
            if name.starts_with("claude-opus-4-5") {
                STANDARD
            } else if name.starts_with("claude-opus-4-6") || name.starts_with("claude-sonnet-4-6") {
                &["low", "medium", "high", "max"]
            } else if [
                "opus-4-7", "opus-4-8", "opus-5", "sonnet-5", "haiku-5", "fable-5", "mythos-5",
            ]
            .iter()
            .any(|s| name[7..].starts_with(s))
            {
                &["low", "medium", "high", "xhigh", "max"]
            } else if name.starts_with("claude-3-7") || name.contains("-4-") {
                TOGGLE
            } else {
                &[]
            }
        }
        Ollama | OllamaCloud
            if row["capabilities"]
                .as_array()
                .is_some_and(|a| !a.iter().any(|v| v == "thinking")) =>
        {
            &[]
        }
        Ollama | OllamaCloud
            if name.starts_with("gpt-oss")
                || row["details"]["family"] == "gptoss"
                || row["model_info"]["general.architecture"] == "gptoss" =>
        {
            STANDARD
        }
        Ollama | OllamaCloud
            if row["capabilities"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "thinking")) =>
        {
            TOGGLE
        }
        MiniMax if name.starts_with("MiniMax-M4") || name == "MiniMax-M3.1-Flash" => {
            &["low", "medium", "high", "xhigh", "max"]
        }
        Zai | ZaiCoding if provider.preserves_glm_thinking(name) => TOGGLE,
        Alibaba
            if name.starts_with("qwen4-")
                || name.starts_with("qwen3.5-")
                || name.starts_with("qwen3.6-") =>
        {
            TOGGLE
        }
        Kimi if name.starts_with("kimi-k2.5") => TOGGLE,
        Kimi if name.starts_with("kimi-k3") => &["low", "high", "max"],
        Xai if name.starts_with("grok-3-mini") => &["low", "high"],
        Xai if name.starts_with("grok-4.3") => &["none", "low", "medium", "high"],
        Xai if ["grok-4.5", "grok-4.6", "grok-4.7"]
            .iter()
            .any(|s| name.starts_with(s)) =>
        {
            STANDARD
        }
        Perplexity if name == "sonar-deep-research" => STANDARD,
        Copilot if row["capabilities"]["supports"]["reasoningEffort"] == true => STANDARD,
        OpenAi | CustomOpenAi | OmniRoute | HuggingFace | Kimi | Perplexity
            if supports("reasoning_effort") =>
        {
            STANDARD
        }
        // Many compatible catalogs expose only deployment aliases.
        CustomOpenAi if !row["supported_parameters"].is_array() || supports("reasoning") => {
            STANDARD
        }
        _ => &[],
    }
}

fn choices(provider: Protocol, model: &str, catalog: &Value) -> Vec<ReasoningOption> {
    if provider == Protocol::ChatGptPlan {
        return super::chatgpt::reasoning_options(Some(catalog), model);
    }
    let id = match provider {
        Protocol::HuggingFace => model.split(':').next().unwrap_or(model),
        Protocol::Gemini => model.strip_prefix("models/").unwrap_or(model),
        Protocol::OpenRouter => model
            .strip_suffix(":nitro")
            .or_else(|| model.strip_suffix(":floor"))
            .unwrap_or(model),
        _ => model,
    };
    let row = limits::model_entry(catalog, id).unwrap_or(&Value::Null);
    let caps = &row["capabilities"]["effort"];
    if row["reasoning"] == false
        || caps["supported"] == false
        || row["supports_reasoning_effort"] == false
        || row["capabilities"]["supports"]["reasoningEffort"] == false
    {
        return vec![];
    }
    let mut levels = Vec::new();
    if provider == Protocol::DeepSeek {
        levels.push("none");
        levels.extend(super::deepseek::deepseek_catalog_levels(
            Some(catalog),
            model,
        ));
    } else if let Some(list) = [
        &row["reasoning"]["supported_efforts"],
        &row["supported_reasoning_levels"],
        &row["supported_reasoning_efforts"],
        &row["reasoning_efforts"],
        &row["effort"]["supported_levels"],
        &row["supportedReasoningEfforts"],
        &row["capabilities"]["supportedReasoningEfforts"],
        &row["thinking"]["values"],
        &caps["supported_levels"],
    ]
    .iter()
    .find_map(|v| v.as_array())
    {
        for entry in list {
            let name = entry
                .as_str()
                .or_else(|| entry["effort"].as_str())
                .or_else(|| entry.as_bool().map(|b| if b { "on" } else { "off" }));
            if let Some(name) = name.filter(|s| valid(provider, s) && *s != "default")
                && !levels.contains(&name)
            {
                levels.push(name);
            }
        }
    } else if provider.uses_anthropic() && caps.get("low").is_some() {
        for n in ["low", "medium", "high", "xhigh", "max"] {
            if caps[n] == true || caps[n]["supported"] == true {
                levels.push(n)
            }
        }
    } else {
        levels.extend_from_slice(fallback(provider, id, row));
    }
    if row["reasoning"]["mandatory"] == true {
        levels.retain(|v| !matches!(*v, "none" | "off"));
    }
    if levels.is_empty() || levels == ["off"] {
        return vec![];
    }
    let order = [
        "none", "off", "on", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
    ];
    levels.sort_by_key(|v| order.iter().position(|k| k == v));
    let current = [
        &row["reasoning"]["default_effort"],
        &row["default_reasoning_level"],
        &row["defaultReasoningEffort"],
        &row["thinking"]["default"],
    ]
    .iter()
    .find_map(|v| {
        v.as_str()
            .filter(|x| valid(provider, x))
            .or_else(|| v.as_bool().map(|b| if b { "on" } else { "off" }))
    });
    let mut result = vec![ReasoningOption {
        key: "default".into(),
        label: "model default".into(),
        hint: current.map_or_else(
            || "use the provider default".into(),
            |d| format!("currently {d}"),
        ),
    }];
    for key in levels {
        let hint = match key {
            "none" | "off" => "disable thinking",
            "on" => "enable thinking",
            "low" | "minimal" => "lower latency",
            "medium" => "balanced",
            "high" => "more reasoning",
            _ => "more time and tokens",
        };
        result.push(ReasoningOption {
            key: key.into(),
            label: if provider == Protocol::DeepSeek && key == "none" {
                "off".into()
            } else {
                key.into()
            },
            hint: hint.into(),
        });
    }
    result
}

pub(super) fn apply(
    body: &mut Value,
    provider: Protocol,
    model: &str,
    effort: &str,
    responses: bool,
    reply: u32,
) {
    let toggle = matches!(effort, "on" | "off");
    if !valid(provider, effort) || effort == "default" || provider == Protocol::DeepSeek {
        return;
    }
    if provider == Protocol::Alibaba {
        if toggle {
            body["enable_thinking"] = json!(effort == "on");
        }
    } else if provider.uses_ollama() {
        body["think"] = if toggle {
            json!(effort == "on")
        } else {
            json!(effort)
        };
    } else if provider.uses_anthropic() {
        if toggle {
            if effort == "off" {
                body["thinking"] = json!({"type":"disabled"});
            } else if reply > 1024 {
                body["thinking"] =
                    json!({"type":"enabled","budget_tokens":(reply/2).clamp(1024,8192)});
            }
        } else {
            if !model.starts_with("claude-opus-4-5") {
                body["thinking"] = json!({"type":"adaptive"});
            }
            body["output_config"]["effort"] = json!(effort);
        }
    } else if provider == Protocol::Gemini {
        let config = &mut body["generationConfig"]["thinkingConfig"];
        if model
            .trim_start_matches("models/")
            .starts_with("gemini-2.5")
        {
            config["thinkingBudget"] = json!(match effort {
                "off" | "none" => 0,
                "low" => 1024,
                "medium" => 4096,
                _ => 8192,
            });
        } else {
            config["thinkingLevel"] = json!(effort.to_ascii_uppercase());
        }
    } else if toggle
        && matches!(
            provider,
            Protocol::Kimi | Protocol::Zai | Protocol::ZaiCoding
        )
    {
        body["thinking"] = json!({"type":if effort=="on"{"enabled"}else{"disabled"}});
    } else if responses || provider == Protocol::OpenRouter {
        body["reasoning"]["effort"] = json!(effort);
    } else {
        body["reasoning_effort"] = json!(effort);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Protocol::*;

    fn keys(protocol: Protocol, model: &str, row: Value) -> Vec<String> {
        choices(protocol, model, &row)
            .into_iter()
            .map(|o| o.key)
            .collect()
    }

    #[test]
    fn chatgpt_preserves_model_specific_efforts_through_request() {
        let model = "gpt-6.3-astra";
        let catalog = json!({"models": [
            {"slug": model, "default_reasoning_level": "low", "supported_reasoning_levels": [
                {"effort":"low"}, {"effort":"persistent","description":"Keep working"},
                "new_level", "persistent", "bad\nlevel", "", "default"
            ]},
            {"slug":"other", "supported_reasoning_levels":["low"]}
        ]});
        let options = choices(ChatGptPlan, model, &catalog);
        assert_eq!(options[2].hint, "Keep working");
        assert_eq!(
            keys(ChatGptPlan, "other", catalog.clone()),
            ["default", "low"]
        );
        assert_eq!(
            keys(ChatGptPlan, model, catalog),
            ["default", "low", "persistent", "new_level"]
        );
        for option in options {
            let mut body = json!({});
            apply(&mut body, ChatGptPlan, model, &option.key, true, 4096);
            if option.key == "default" {
                assert_eq!(body, json!({}));
            } else {
                assert_eq!(body["reasoning"]["effort"], option.key);
            }
        }
        assert!(!valid(OpenAi, "persistent"));
    }

    #[test]
    fn exact_capability_lists_win_and_explicit_denials_are_respected() {
        let meta = json!({"data":[{"id":"owner/model","reasoning":{"supported_efforts":["xhigh","high","low","none","low","bad"],"default_effort":"high"}}]});
        assert_eq!(
            keys(HuggingFace, "owner/model:fastest", meta),
            ["default", "none", "low", "high", "xhigh"]
        );
        assert_eq!(
            keys(Ollama, "local", json!({"thinking":{"values":[true,false]}})),
            ["default", "off", "on"]
        );
        assert_eq!(
            keys(
                Ollama,
                "alias",
                json!({"details":{"family":"gptoss"},"capabilities":["thinking"]})
            ),
            ["default", "low", "medium", "high"]
        );
        assert!(keys(Ollama, "gpt-oss", json!({"capabilities":["completion"]})).is_empty());
        assert_eq!(
            keys(
                Ollama,
                "alias",
                json!({"thinking":{"values":["low","high","extended"]}})
            ),
            ["default", "extended", "low", "high"]
        );
        assert!(keys(OllamaCloud, "local", json!({"thinking":{"values":[false]}})).is_empty());
        assert_eq!(
            keys(
                Copilot,
                "test",
                json!({"models":[{"id":"test","supportedReasoningEfforts":["low","high"]}]})
            ),
            ["default", "low", "high"]
        );
        assert_eq!(
            keys(
                Anthropic,
                "claude-opus-4-7",
                json!({"capabilities":{"effort":{"low":{"supported":true},"max":{"supported":false},"high":{"supported":true}}}})
            ),
            ["default", "low", "high"]
        );
        assert!(keys(OpenAi, "gpt-5.4", json!({"supported_reasoning_levels":[]})).is_empty());
        assert!(
            keys(
                CustomOpenAi,
                "legacy",
                json!({"supported_parameters":["tools"]})
            )
            .is_empty()
        );
        assert_eq!(
            keys(CustomOpenAi, "alias", json!({"data":[{"id":"alias"}]})),
            ["default", "low", "medium", "high"]
        );
        assert!(keys(CustomOpenAi, "alias", json!({"reasoning":false})).is_empty());
        assert_eq!(
            keys(
                CustomOpenAi,
                "alias",
                json!({"supported_reasoning_efforts":["high","xhigh"]})
            ),
            ["default", "high", "xhigh"]
        );
        assert!(keys(Gemini, "gemini-2.0-flash", Value::Null).is_empty());
        assert!(keys(OpenRouter, "vendor/plain", Value::Null).is_empty());
    }
    #[test]
    fn provider_specific_request_fields_do_not_override_default() {
        for (provider, model, level, responses, pointer, want) in [
            (Ollama, "gpt-oss", "high", false, "/think", json!("high")),
            (OllamaCloud, "cloud", "off", false, "/think", json!(false)),
            (
                Gemini,
                "gemini-2.5-flash",
                "off",
                false,
                "/generationConfig/thinkingConfig/thinkingBudget",
                json!(0),
            ),
            (
                Gemini,
                "gemini-3.1-pro-preview",
                "medium",
                false,
                "/generationConfig/thinkingConfig/thinkingLevel",
                json!("MEDIUM"),
            ),
            (
                Anthropic,
                "claude-opus-4-7",
                "xhigh",
                false,
                "/output_config/effort",
                json!("xhigh"),
            ),
            (
                CustomAnthropic,
                "claude-sonnet-4-5",
                "on",
                false,
                "/thinking/budget_tokens",
                json!(1024),
            ),
            (
                OpenRouter,
                "vendor/name",
                "high",
                false,
                "/reasoning/effort",
                json!("high"),
            ),
            (
                Zai,
                "glm-4.7",
                "on",
                false,
                "/thinking/type",
                json!("enabled"),
            ),
            (
                Kimi,
                "kimi-k2.5",
                "off",
                false,
                "/thinking/type",
                json!("disabled"),
            ),
            (
                Xai,
                "grok-4.3",
                "none",
                true,
                "/reasoning/effort",
                json!("none"),
            ),
            (
                OpenAi,
                "gpt-5",
                "minimal",
                false,
                "/reasoning_effort",
                json!("minimal"),
            ),
            (
                HuggingFace,
                "owner/name",
                "xhigh",
                false,
                "/reasoning_effort",
                json!("xhigh"),
            ),
        ] {
            let mut body = json!({});
            apply(&mut body, provider, model, "default", responses, 2048);
            assert_eq!(body, json!({}));
            apply(&mut body, provider, model, level, responses, 2048);
            assert_eq!(body.pointer(pointer), Some(&want), "{model}");
        }
    }
}
