//! Stub GitHub Copilot provider for builds without the SDK.
//!
//! The Microsoft Copilot SDK requires dynamic OpenSSL 3 on Linux, which
//! fully static musl binaries cannot provide. Those builds keep the same
//! provider API but report that Copilot is unavailable.

use crate::{
    cancellation::Cancellation,
    providers::{ModelLimits, PromptOptions, Usage},
    sessions::TranscriptMessage,
};
use serde_json::Value;
use std::{io, time::Duration};

const UNAVAILABLE: &str = "the GitHub Copilot provider is not available in this build";

pub enum AccountAction {
    Use(String),
    SignIn,
    Switch,
    Reauthenticate(String),
    Logout(String),
}

pub fn account_choices(_login: Option<String>) -> Vec<(String, AccountAction)> {
    vec![(
        "GitHub Copilot is unavailable in this build".into(),
        AccountAction::SignIn,
    )]
}

impl AccountAction {
    pub fn run(self) -> io::Result<bool> {
        Err(io::Error::other(UNAVAILABLE))
    }
}

pub fn active_login(_cancel: Option<&Cancellation>) -> io::Result<Option<String>> {
    Ok(None)
}

pub(crate) fn cached_limits(_model: &str) -> Option<ModelLimits> {
    None
}

pub fn models(_cancel: Option<&Cancellation>) -> io::Result<(Vec<String>, Option<Value>)> {
    Err(io::Error::other(UNAVAILABLE))
}

pub fn prompt(
    _model: &str,
    _messages: &[TranscriptMessage],
    _timeout: Option<Duration>,
    _cancel: Option<&Cancellation>,
    _options: PromptOptions<'_>,
    _capi: Value,
    _on_text: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Usage> {
    Err(io::Error::other(UNAVAILABLE))
}
