//! Gemini catalog pagination.

use super::{
    Cancellation, Protocol,
    catalog::{CatalogPage, catalog_page},
    percent_encode,
};
use serde_json::{Value, json};
use std::io;
use std::time::Duration;

pub(super) fn gemini_models(
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<(Vec<String>, Option<Value>)> {
    let mut catalog = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let mut seen = std::collections::HashSet::new();
    let mut path = "/models?pageSize=200".to_owned();
    loop {
        let response = match catalog_page(
            Protocol::Gemini,
            base_url,
            &path,
            api_key,
            cancellation,
            true,
            Duration::from_secs(15),
        )? {
            CatalogPage::Data(response) => response,
            CatalogPage::End => break,
            CatalogPage::Unavailable => {
                names.clear();
                break;
            }
        };
        catalog.extend(response["models"].as_array().into_iter().flatten().cloned());
        if let Some(models) = response["models"].as_array() {
            for model in models {
                if let Some(methods) = model["supportedGenerationMethods"].as_array()
                    && !methods.is_empty()
                    && !methods.iter().any(|method| method == "generateContent")
                {
                    continue;
                }
                if let Some(name) = model["name"].as_str().filter(|name| !name.is_empty()) {
                    names.insert(name.strip_prefix("models/").unwrap_or(name).to_owned());
                }
            }
        }
        let Some(token) = response["nextPageToken"]
            .as_str()
            .filter(|token| !token.is_empty())
        else {
            break;
        };
        if !seen.insert(token.to_owned()) {
            break;
        }
        path = format!("/models?pageSize=200&pageToken={}", percent_encode(token));
    }
    if names.is_empty() {
        return Ok((
            [
                "gemini-2.5-pro",
                "gemini-2.5-flash",
                "gemini-2.5-flash-lite",
                "gemini-2.0-flash",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            None,
        ));
    }
    Ok((names.into_iter().collect(), Some(json!({"models":catalog}))))
}
