//! xAI model names and aliases.

use serde_json::Value;
use std::io;

pub(super) fn xai_models(response: &Value) -> io::Result<Vec<String>> {
    const PREFERRED: &[&str] = &["grok-4.7", "grok-4.6", "grok-4.5", "grok-4.3"];
    let mut names = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for model in response["models"].as_array().into_iter().flatten() {
        if let Some(modalities) = model["output_modalities"].as_array()
            && !modalities.is_empty()
            && !modalities.iter().any(|value| value == "text")
        {
            continue;
        }
        let Some(id) = model["id"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        let aliases = model["aliases"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        for name in std::iter::once(id)
            .chain(aliases)
            .filter(|name| !name.is_empty())
        {
            if seen.insert(name) {
                names.push(name.to_owned());
            }
        }
    }
    if names.is_empty() {
        return Err(io::Error::other(
            "xAI returned no language models for this key",
        ));
    }
    names.sort_by_key(|name| {
        PREFERRED
            .iter()
            .position(|preferred| *preferred == name)
            .unwrap_or(PREFERRED.len())
    });
    Ok(names)
}
