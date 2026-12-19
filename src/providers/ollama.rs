//! Ollama model inventory and context size discovery.

use super::{Cancellation, Protocol, limits};
use serde::Deserialize;
use serde_json::Value;
use std::io;
use std::time::Duration;

pub(super) const DEFAULT_HOST: &str = "http://localhost:11434";

#[derive(Deserialize)]
struct Tags {
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    name: String,
}

pub(crate) fn advertised_context(
    base_url: Option<&str>,
    model: &str,
    timeout: Duration,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<Option<u32>> {
    limits::ollama_show(
        Protocol::Ollama,
        base_url,
        model,
        timeout,
        api_key,
        cancellation,
    )
    .map(|limits| limits.context)
}

pub(super) fn context_limit(body: &Value) -> Option<u32> {
    let info = body["model_info"].as_object()?;
    // A vision encoder may advertise a much shorter sequence length than
    // the language model. Prefer the selected text architecture when known.
    if let Some(architecture) = info.get("general.architecture").and_then(Value::as_str)
        && let Some(n) = info
            .get(&format!("{architecture}.context_length"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
    {
        return Some(n);
    }
    info.iter()
        .filter(|(key, _)| key.ends_with(".context_length"))
        .filter_map(|(_, value)| u32::try_from(value.as_u64()?).ok())
        .filter(|limit| *limit > 0)
        .min()
}

pub(super) fn model_names(value: Value) -> io::Result<Vec<String>> {
    serde_json::from_value::<Tags>(value)
        .map(|tags| tags.models.into_iter().map(|model| model.name).collect())
        .map_err(|error| io::Error::other(format!("unexpected Ollama response: {error}")))
}
