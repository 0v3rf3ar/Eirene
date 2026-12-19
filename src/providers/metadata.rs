//! Short-lived model metadata scoped to the endpoint and credential.

use std::io;
use std::time::{Duration, Instant};

// Keep successful capability probes local to this process and scoped to the endpoint and key.
pub(super) type ModelMetadata<T> =
    std::sync::Mutex<Vec<(String, String, Option<[u8; 32]>, Instant, T)>>;
pub(super) const METADATA_TTL: Duration = Duration::from_secs(300);
// Optional probes have a fallback and should not hold up generation for seconds.
pub(crate) const PROMPT_PROBE_TIMEOUT: Duration = Duration::from_secs(1);

pub(super) fn cached_metadata<T: Clone>(
    cache: &ModelMetadata<T>,
    endpoint: &str,
    model: &str,
    credential: Option<&str>,
    fetch: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let credential = credential.map(|key| crate::identity::sha256(key.as_bytes()));
    let mut entries = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    entries.retain(|entry| entry.3.elapsed() < METADATA_TTL);
    if let Some(entry) = entries
        .iter()
        .find(|entry| entry.0 == endpoint && entry.1 == model && entry.2 == credential)
    {
        return Ok(entry.4.clone());
    }
    drop(entries);
    let value = fetch()?;
    let mut entries = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    entries.retain(|entry| entry.0 != endpoint || entry.1 != model || entry.2 != credential);
    if entries.len() >= 32 {
        entries.remove(0);
    }
    entries.push((
        endpoint.into(),
        model.into(),
        credential,
        Instant::now(),
        value.clone(),
    ));
    Ok(value)
}
