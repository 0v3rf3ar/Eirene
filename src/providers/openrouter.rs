//! OpenRouter catalog and routing metadata.

use super::{
    Cancellation, Protocol,
    http::{authenticated, buffered, parse_response_for, provider_curl, redact_error},
    metadata::{ModelMetadata, cached_metadata},
};
use serde_json::Value;
use std::io;
use std::time::Duration;

pub(super) fn openrouter_catalog(
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
    timeout: Duration,
) -> io::Result<std::sync::Arc<Value>> {
    static CATALOG: ModelMetadata<std::sync::Arc<Value>> = std::sync::Mutex::new(Vec::new());
    let protocol = Protocol::OpenRouter;
    let url = protocol.url(base_url, "/models")?;
    cached_metadata(&CATALOG, &url, "", api_key, || {
        let mut command = provider_curl(protocol, &url, Some(timeout));
        let input = authenticated(&mut command, protocol, api_key, None)?;
        let stdout = buffered(command, input, cancellation)?;
        let catalog = parse_response_for(&stdout, protocol.label())
            .map_err(|error| redact_error(error, api_key))?;
        if catalog["data"].as_array().is_none_or(Vec::is_empty) {
            return Err(io::Error::other("OpenRouter did not return a model list"));
        }
        Ok(std::sync::Arc::new(catalog))
    })
}
