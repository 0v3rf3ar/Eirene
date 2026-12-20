//! Anthropic catalog pagination and fast mode cooldown.

use super::{
    Cancellation, Protocol,
    catalog::{CatalogPage, catalog_page},
    percent_encode,
};
use serde_json::{Value, json};
use std::io;
use std::time::{Duration, Instant};

pub(super) fn anthropic_models(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<(Vec<String>, Option<Value>)> {
    const FALLBACK: &[&str] = &[
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5-2",
    ];
    let has_fallback = protocol == Protocol::Anthropic;
    let mut catalog = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let mut seen = std::collections::HashSet::new();
    let mut path = "/models?limit=100".to_owned();
    loop {
        let response = match catalog_page(
            protocol,
            base_url,
            &path,
            api_key,
            cancellation,
            has_fallback,
            Duration::from_secs(15),
        )? {
            CatalogPage::Data(response) => response,
            CatalogPage::End => break,
            CatalogPage::Unavailable => {
                names.clear();
                break;
            }
        };
        let rows = response["data"]
            .as_array()
            .filter(|rows| !rows.is_empty())
            .or_else(|| response["models"].as_array());
        for row in rows.into_iter().flatten() {
            if let Some(name) = row["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .or_else(|| row["name"].as_str())
                .or_else(|| row.as_str())
                .filter(|name| !name.is_empty())
            {
                names.insert(name.to_owned());
                catalog.push(row.clone());
            }
        }
        let Some(token) = response["last_id"]
            .as_str()
            .filter(|token| !token.is_empty() && response["has_more"] == true)
        else {
            break;
        };
        if !seen.insert(token.to_owned()) {
            break;
        }
        path = format!("/models?limit=100&after_id={}", percent_encode(token));
    }
    if names.is_empty() && has_fallback {
        return Ok((
            FALLBACK.iter().map(|name| (*name).to_owned()).collect(),
            None,
        ));
    }
    if names.is_empty() {
        return Err(io::Error::other(format!(
            "{} did not return a model list",
            protocol.label()
        )));
    }
    Ok((
        names.into_iter().rev().collect(),
        Some(json!({"data":catalog})),
    ))
}

pub(super) static ANTHROPIC_FAST_COOLDOWN: std::sync::Mutex<Option<Instant>> =
    std::sync::Mutex::new(None);

pub fn anthropic_fast_cooling() -> bool {
    ANTHROPIC_FAST_COOLDOWN
        .lock()
        .is_ok_and(|deadline| deadline.is_some_and(|deadline| Instant::now() < deadline))
}
