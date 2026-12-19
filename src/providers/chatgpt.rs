//! ChatGPT plan credentials, model capabilities and service tiers.

pub(crate) mod auth;
use super::{
    Cancellation, Protocol, ReasoningOption,
    http::{authenticated, buffered, parse_response_for, percent_encode, provider_curl},
    limits, reasoning,
};
use serde_json::{Value, json};
use std::io;
use std::process::Stdio;
use std::time::{Duration, Instant};

pub(super) const CHATGPT_RESOURCE: &str = "https://api.openai.com/v1";
const CHATGPT_SCOPE: &str = "chatgpt.tokens.use.direct";

pub(super) fn access_token(
    cancellation: Option<&Cancellation>,
    timeout: Duration,
) -> io::Result<String> {
    let sign_in = || {
        io::Error::other(
            "ChatGPT plan credentials are missing or expired; sign in using /connect chatgpt-plan",
        )
    };
    let started = Instant::now();
    let path = crate::sessions::data_dir()?.join("chatgpt/auth.json");
    if !path.is_file() {
        return Err(sign_in());
    }
    let lock = crate::storage::private_file()
        .create(true)
        .open(path.with_extension("lock"))?;
    loop {
        if let Some(cancellation) = cancellation {
            cancellation.check()?;
        }
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "ChatGPT credential lock timed out",
                ));
            }
            Err(_) => return Err(io::Error::other("could not lock ChatGPT credentials")),
        }
    }
    let original = std::fs::read(&path).map_err(|_| sign_in())?;
    let mut store: Value = serde_json::from_slice(&original).map_err(|_| sign_in())?;
    let active = store["active"].as_str().ok_or_else(sign_in)?.to_owned();
    let record = store["accounts"]
        .as_object_mut()
        .and_then(|accounts| accounts.get_mut(&active))
        .and_then(Value::as_object_mut)
        .ok_or_else(sign_in)?;
    let refresh = record
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(sign_in)?;
    let scopes: Vec<_> = record
        .get("scopes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !scopes.contains(&CHATGPT_SCOPE) || !scopes.contains(&"resource.invoke") {
        return Err(sign_in());
    }
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    };
    if record
        .get("expires_at")
        .and_then(Value::as_f64)
        .unwrap_or_default()
        > now() + 30.0
        && let Some(key) = record
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
    {
        return Ok(key.to_owned());
    }
    let client = record
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|client| !client.is_empty())
        .ok_or_else(sign_in)?;
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", client),
        ("refresh_token", refresh),
        ("resource", CHATGPT_RESOURCE),
    ]
    .into_iter()
    .map(|(key, value)| format!("{key}={}", percent_encode(value)))
    .collect::<Vec<_>>()
    .join("&");
    let budget = timeout.saturating_sub(started.elapsed());
    if budget < Duration::from_millis(1) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "ChatGPT credential refresh timed out",
        ));
    }
    let mut command = provider_curl(
        Protocol::ChatGptPlan,
        "https://auth.openai.com/api/accounts/oauth/token",
        Some(budget),
    );
    authenticated(&mut command, Protocol::ChatGptPlan, None, None)?;
    command.args([
        "--header",
        "Content-Type: application/x-www-form-urlencoded",
        "--data-binary",
        "@-",
    ]);
    command.stdin(Stdio::piped());
    let response = buffered(command, Some(form), cancellation)?;
    let status = response
        .rsplit(|byte| *byte == b'\n')
        .next()
        .and_then(|line| line.strip_prefix(b"HTTP_STATUS="))
        .and_then(|code| std::str::from_utf8(code).ok()?.parse().ok());
    if status.is_some_and(crate::connection::retryable_http) {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "ChatGPT sign-in service temporarily unavailable",
        ));
    }
    // OAuth errors can contain credentials. Never include a response body in errors.
    let tokens = parse_response_for(&response, "ChatGPT sign-in").map_err(|_| sign_in())?;
    let access = tokens["access_token"]
        .as_str()
        .filter(|key| !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_graphic()))
        .ok_or_else(sign_in)?
        .to_owned();
    let refresh = tokens["refresh_token"]
        .as_str()
        .filter(|key| !key.is_empty())
        .ok_or_else(sign_in)?;
    let lifetime = tokens["expires_in"]
        .as_u64()
        .or_else(|| tokens["expires_in"].as_str()?.parse().ok())
        .filter(|&value| value > 0)
        .ok_or_else(sign_in)?;
    let scopes = tokens["scope"]
        .as_str()
        .map_or(scopes, |scope| scope.split_whitespace().collect());
    if !tokens["token_type"]
        .as_str()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"))
        || !scopes.contains(&CHATGPT_SCOPE)
        || !scopes.contains(&"resource.invoke")
    {
        return Err(sign_in());
    }
    record.insert("scopes".into(), json!(scopes));
    record.insert("access_token".into(), json!(access));
    record.insert("refresh_token".into(), json!(refresh));
    record.insert("expires_at".into(), json!(now() + lifetime as f64));
    if let Some(id) = tokens["id_token"].as_str().filter(|id| !id.is_empty()) {
        record.insert("id_token".into(), json!(id));
    }
    let mut bytes = serde_json::to_vec_pretty(&store)?;
    bytes.push(b'\n');
    crate::storage::replace(&path, &bytes, || {
        if std::fs::read(&path)? != original {
            return Err(io::Error::other(
                "ChatGPT credentials changed during refresh",
            ));
        }
        Ok(())
    })?;
    Ok(access)
}

pub(super) fn lowest_effort(catalog: &Value, model: &str) -> &'static str {
    let choices = reasoning_options(Some(catalog), model);
    ["none", "minimal", "low", "medium", "high", "xhigh"]
        .into_iter()
        .find(|level| choices.iter().any(|choice| choice.key == *level))
        .unwrap_or("default")
}

#[cfg(unix)]
pub fn background_effort(model: &str, cancel: &Cancellation) -> &'static str {
    let timeout = Duration::from_secs(3);
    let Some(catalog) = access_token(Some(cancel), timeout).ok().and_then(|key| {
        limits::cached_catalog(
            Protocol::ChatGptPlan,
            None,
            Some(&key),
            timeout,
            Some(cancel),
        )
        .ok()
    }) else {
        return "default";
    };
    lowest_effort(&catalog, model)
}

pub fn reasoning_options(catalog: Option<&Value>, model: &str) -> Vec<ReasoningOption> {
    let entry = catalog
        .and_then(|catalog| catalog["models"].as_array())
        .and_then(|rows| rows.iter().rev().find(|row| row["slug"] == model));
    let default = entry
        .and_then(|row| row["default_reasoning_level"].as_str())
        .filter(|value| !value.is_empty());
    let mut options = vec![ReasoningOption {
        key: "default".into(),
        label: "model default".into(),
        hint: default.map_or_else(
            || "use the model's default".to_owned(),
            |value| format!("currently {value}"),
        ),
    }];
    for level in entry
        .and_then(|row| row["supported_reasoning_levels"].as_array())
        .into_iter()
        .flatten()
    {
        let Some(effort) = level.as_str().or_else(|| level["effort"].as_str()) else {
            continue;
        };
        if !reasoning::valid(Protocol::ChatGptPlan, effort)
            || options.iter().any(|option| option.key == effort)
        {
            continue;
        }
        options.push(ReasoningOption {
            key: effort.into(),
            label: effort.into(),
            hint: level["description"].as_str().unwrap_or_default().into(),
        });
    }
    for option in &mut options {
        option.hint.retain(|ch| !ch.is_control());
    }
    options
}

pub(super) fn fast_tier(
    model: &str,
    key: &str,
    timeout: Duration,
    cancellation: Option<&Cancellation>,
) -> io::Result<Option<String>> {
    let catalog = limits::cached_catalog(
        Protocol::ChatGptPlan,
        None,
        Some(key),
        timeout,
        cancellation,
    )?;
    let tier = catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["slug"] == model)
        .and_then(|row| row["service_tiers"].as_array())
        .and_then(|tiers| {
            tiers.iter().find_map(|tier| {
                let id = tier.as_str().or_else(|| tier["id"].as_str())?;
                let name = tier["name"].as_str().unwrap_or(id);
                (!id.is_empty()
                    && (name.eq_ignore_ascii_case("fast")
                        || id.eq_ignore_ascii_case("fast")
                        || id.eq_ignore_ascii_case("priority")))
                .then(|| id.to_owned())
            })
        });
    Ok(tier)
}

pub(super) fn append_session_headers(
    config: &mut String,
    session_id: Option<&str>,
    turn_state: Option<&str>,
) {
    // The plan endpoint uses session headers for cache affinity. Reuse
    // the validated conversation UUID across retries, tools and resumes.
    // Keep it in curl's stdin config, including on compressed uploads.
    if let Some(id) = session_id.and_then(|key| uuid::Uuid::try_parse(key).ok()) {
        config.push_str(&format!(
            "header = \"session-id: {id}\"\nheader = \"thread-id: {id}\"\n"
        ));
    }
    if let Some(state) = turn_state {
        config.push_str("header = \"x-codex-turn-state: ");
        super::http::append_config_value(config, state);
        config.push_str("\"\n");
    }
}

// Keep the initial user boundary eligible after tool outputs move the
// implicit breakpoint. Never pad a short prompt or cache across session keys.
pub(super) fn mark_tool_prompt(body: &mut Value, model: &str) {
    let Some(version) = model.strip_prefix("gpt-").and_then(|v| v.split('-').next()) else {
        return;
    };
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    if !matches!(
        (major.parse::<u32>(), minor.parse::<u32>()),
        (Ok(5), Ok(6..)) | (Ok(6..), Ok(_))
    ) {
        return;
    }
    if let Some(message) = body["input"]
        .as_array_mut()
        .and_then(|rows| rows.last_mut())
        && message["role"] == "user"
        && let Some(part) = message["content"]
            .as_array_mut()
            .and_then(|parts| parts.last_mut())
        && part["type"] == "input_text"
        && part["text"].as_str().is_some_and(|text| !text.is_empty())
    {
        part["prompt_cache_breakpoint"] = json!({"mode":"explicit"});
    }
}

pub(super) fn remove_tool_breakpoint(body: &mut Value) -> bool {
    body["input"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .rev()
        .filter_map(|row| {
            row.get_mut("content")?
                .as_array_mut()?
                .last_mut()?
                .as_object_mut()
        })
        .any(|part| part.remove("prompt_cache_breakpoint").is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_headers_require_a_valid_conversation_id() {
        let mut config = String::new();
        append_session_headers(&mut config, None, None);
        append_session_headers(&mut config, Some("invalid\nheader"), None);
        assert!(config.is_empty());
        let id = uuid::Uuid::new_v4().to_string();
        append_session_headers(&mut config, Some(&id), None);
        assert_eq!(config.matches(&id).count(), 2);
    }
    #[test]
    fn chatgpt_breakpoint_preserves_previous_messages_and_can_be_removed() {
        let prompt = json!({"input":[
            {"role":"user","content":[{"type":"input_text","text":"old"}]},
            {"role":"user","content":[{"type":"input_text","text":"current"}]}
        ]});
        for model in ["gpt-5.5", "gpt-5-mini", "custom", "gpt-6x"] {
            let mut body = prompt.clone();
            mark_tool_prompt(&mut body, model);
            assert_eq!(body, prompt);
        }
        for model in ["gpt-5.6", "gpt-6.3-astra"] {
            let mut body = prompt.clone();
            mark_tool_prompt(&mut body, model);
            assert_eq!(body["input"][0], prompt["input"][0]);
            assert_eq!(
                body["input"][1]["content"][0]["prompt_cache_breakpoint"]["mode"],
                "explicit"
            );
            assert!(remove_tool_breakpoint(&mut body));
            assert_eq!(body, prompt);
            assert!(!remove_tool_breakpoint(&mut body));
        }
    }
}
