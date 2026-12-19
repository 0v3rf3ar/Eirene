//! Shared model discovery and paginated catalog requests.

use super::{
    Cancellation, Protocol,
    anthropic::anthropic_models,
    chatgpt,
    gemini::gemini_models,
    http::{authenticated, buffered, curl, parse_response_for, provider_curl, redact_error},
    ollama,
    openrouter::openrouter_catalog,
    xai::xai_models,
};
use serde_json::Value;
use std::io;
use std::time::Duration;

pub fn models(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<Vec<String>> {
    discover_models(protocol, base_url, api_key, cancellation).map(|(names, _)| names)
}

pub fn discover_models(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<(Vec<String>, Option<Value>)> {
    if protocol == Protocol::Copilot {
        return crate::providers::copilot::models(cancellation);
    }
    if protocol == Protocol::Gemini {
        return gemini_models(base_url, api_key, cancellation);
    }
    if protocol.uses_anthropic() {
        return anthropic_models(protocol, base_url, api_key, cancellation);
    }
    if protocol == Protocol::OpenRouter {
        let response =
            openrouter_catalog(base_url, api_key, cancellation, Duration::from_secs(15))?;
        let mut names = compatible_model_names(&response);
        if names.is_empty() {
            return Err(io::Error::other("OpenRouter did not return a model list"));
        }
        let tool_models: std::collections::HashSet<_> = response["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|model| {
                model["supported_parameters"]
                    .as_array()
                    .is_some_and(|parameters| parameters.iter().any(|name| name == "tools"))
            })
            .filter_map(|model| model["id"].as_str())
            .collect();
        names.sort_by_key(|name| !tool_models.contains(name.as_str()));
        return Ok((names, Some((*response).clone())));
    }
    let path = if protocol.uses_ollama() {
        "/api/tags"
    } else if protocol == Protocol::Xai {
        "/language-models"
    } else {
        "/models"
    };
    let plan_key = if protocol == Protocol::ChatGptPlan {
        Some(chatgpt::access_token(
            cancellation,
            Duration::from_secs(15),
        )?)
    } else {
        None
    };
    let api_key = plan_key.as_deref().or(api_key);
    let url = protocol.url(base_url, path)?;
    let mut command = provider_curl(protocol, &url, Some(Duration::from_secs(15)));
    let input = authenticated(&mut command, protocol, api_key, None)?;
    let stdout = buffered(command, input, cancellation).map_err(|error| {
        if protocol == Protocol::ChatGptPlan && error.kind() == io::ErrorKind::TimedOut {
            io::Error::new(io::ErrorKind::TimedOut, "ChatGPT model lookup timed out reaching api.openai.com. Check your network or launch eirene with HTTPS_PROXY set.")
        } else {
            error
        }
    })?;
    let fallback = protocol.fallback_models();
    if !fallback.is_empty() && stdout.ends_with(b"\nHTTP_STATUS=404") {
        return Ok((
            fallback.iter().map(|model| (*model).to_owned()).collect(),
            None,
        ));
    }
    let response = parse_response_for(&stdout, protocol.label())
        .map_err(|error| redact_error(error, api_key))?;
    if protocol == Protocol::ChatGptPlan {
        let mut seen = std::collections::HashSet::new();
        let names: Vec<_> = response["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["visibility"] == "list")
            .filter_map(|item| item["slug"].as_str())
            .filter(|name| !name.is_empty() && seen.insert(*name))
            .map(str::to_owned)
            .collect();
        if names.is_empty() {
            return Err(io::Error::other(
                "no models available for this ChatGPT account",
            ));
        }
        return Ok((names, Some(response)));
    }
    if protocol == Protocol::Xai {
        return xai_models(&response).map(|names| (names, Some(response)));
    }
    if protocol == Protocol::HuggingFace {
        let tool_models = response["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|model| {
                model["providers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|route| route["supports_tools"] == true && route["status"] != "error")
            })
            .filter_map(|model| model["id"].as_str())
            .collect::<std::collections::HashSet<_>>();
        let mut names = compatible_model_names(&response);
        if names.is_empty() {
            return Err(io::Error::other("Hugging Face did not return a model list"));
        }
        names.sort_by_key(|name| !tool_models.contains(name.as_str()));
        return Ok((names, Some(response)));
    }
    let (mut names, metadata) = if protocol.uses_ollama() {
        (ollama::model_names(response)?, None)
    } else {
        (compatible_model_names(&response), Some(response))
    };
    if names.is_empty() && !fallback.is_empty() {
        return Ok((
            fallback.iter().map(|model| (*model).to_owned()).collect(),
            None,
        ));
    }
    if names.is_empty() && !protocol.uses_ollama() {
        return Err(io::Error::other(format!(
            "{} did not return a model list",
            protocol.label()
        )));
    }
    if protocol == Protocol::OmniRoute {
        names.retain(|name| !matches!(name.as_str(), "auto/coding" | "auto"));
        return Ok((
            ["auto/coding".to_owned(), "auto".to_owned()]
                .into_iter()
                .chain(names)
                .collect(),
            metadata,
        ));
    }
    if protocol.uses_ollama() {
        names.sort_unstable();
    }
    Ok((names, metadata))
}

pub(super) enum CatalogPage {
    Data(Value),
    End,
    Unavailable,
}

pub(super) fn catalog_page(
    protocol: Protocol,
    base_url: Option<&str>,
    path: &str,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
    has_fallback: bool,
    timeout: Duration,
) -> io::Result<CatalogPage> {
    let mut command = curl(&protocol.url(base_url, path)?, Some(timeout));
    let input = authenticated(&mut command, protocol, api_key, None)?;
    let stdout = match buffered(command, input, cancellation) {
        Ok(stdout) => stdout,
        Err(error)
            if has_fallback
                && matches!(
                    error.kind(),
                    io::ErrorKind::Other | io::ErrorKind::ConnectionAborted
                ) =>
        {
            if let Some(cancellation) = cancellation {
                cancellation.check()?;
            }
            return Ok(CatalogPage::Unavailable);
        }
        Err(error) => return Err(error),
    };
    let status = stdout
        .rsplit(|byte| *byte == b'\n')
        .next()
        .and_then(|line| line.strip_prefix(b"HTTP_STATUS="));
    match parse_response_for(&stdout, protocol.label()) {
        Ok(response) => Ok(CatalogPage::Data(response)),
        Err(_) if has_fallback && matches!(status, Some([b'2', ..])) => {
            Ok(CatalogPage::Unavailable)
        }
        Err(_) if has_fallback && !matches!(status, Some(b"401" | b"403") | None) => {
            Ok(CatalogPage::End)
        }
        Err(error) => Err(redact_error(error, api_key)),
    }
}

fn compatible_model_names(response: &Value) -> Vec<String> {
    let mut names: Vec<_> = response["data"]
        .as_array()
        .filter(|items| !items.is_empty())
        .or_else(|| response["models"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item["id"].as_str().filter(|id| !id.is_empty()))
                .or_else(|| item["name"].as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}
