//! DeepSeek reasoning levels and request settings.

use super::{Cancellation, Protocol, limits};
use serde_json::Value;
use std::io;
use std::time::Duration;

pub fn deepseek_levels(
    base_url: Option<&str>,
    key: Option<&str>,
    model: &str,
    cancellation: Option<&Cancellation>,
    timeout: Duration,
) -> io::Result<Vec<&'static str>> {
    let response =
        limits::cached_catalog(Protocol::DeepSeek, base_url, key, timeout, cancellation)?;
    Ok(deepseek_catalog_levels(Some(&response), model))
}

pub fn deepseek_catalog_levels(response: Option<&Value>, model: &str) -> Vec<&'static str> {
    let levels = ["low", "high", "max"];
    let advertised = response
        .and_then(|response| response["data"].as_array())
        .into_iter()
        .flatten()
        .find(|entry| entry["id"] == model)
        .and_then(|entry| entry["effort"]["supported_levels"].as_array());
    match advertised {
        None => levels.to_vec(),
        Some(advertised) => levels
            .into_iter()
            .filter(|level| advertised.iter().any(|value| value == *level))
            .collect(),
    }
}

#[derive(Clone, Copy)]
pub enum DeepSeekEffort {
    Off,
    Low,
    High,
    Max,
}

impl DeepSeekEffort {
    pub fn parse(value: &str) -> io::Result<Option<Self>> {
        match value {
            "default" => Ok(None),
            "none" => Ok(Some(Self::Off)),
            "low" => Ok(Some(Self::Low)),
            "high" => Ok(Some(Self::High)),
            "max" => Ok(Some(Self::Max)),
            _ => Err(io::Error::other("unsupported DeepSeek reasoning effort")),
        }
    }

    pub(super) fn request_value(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Low => Some("low"),
            Self::High => Some("high"),
            Self::Max => Some("max"),
        }
    }
}
