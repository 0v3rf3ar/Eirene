use crate::cancellation::Cancellation;
use crate::sessions::TranscriptMessage;
use serde::Deserialize;
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHATGPT_RESOURCE: &str = "https://api.openai.com/v1";
const CHATGPT_SCOPE: &str = "chatgpt.tokens.use.direct";

fn chatgpt_token(cancellation: Option<&Cancellation>, timeout: Duration) -> io::Result<String> {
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

const DEFAULT_HOST: &str = "http://localhost:11434";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Protocol {
    #[default]
    Ollama,
    OpenAi,
    ChatGptPlan,
    Copilot,
    CustomOpenAi,
    Anthropic,
    CustomAnthropic,
    OllamaCloud,
    DeepSeek,
    Kimi,
    Perplexity,
    Gemini,
    Xai,
    OmniRoute,
    HuggingFace,
    OpenRouter,
}

impl Protocol {
    const SUPPORTED: [Self; 16] = [
        Self::Ollama,
        Self::OpenAi,
        Self::ChatGptPlan,
        Self::Copilot,
        Self::CustomOpenAi,
        Self::Anthropic,
        Self::CustomAnthropic,
        Self::OllamaCloud,
        Self::DeepSeek,
        Self::Kimi,
        Self::Perplexity,
        Self::Gemini,
        Self::Xai,
        Self::OmniRoute,
        Self::HuggingFace,
        Self::OpenRouter,
    ];

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "ollama-local" | "local-ollama" => Some(Self::Ollama),
            "chatgpt" | "openai" => Some(Self::OpenAi),
            "chatgpt-plan" | "chatgpt-direct" | "chatgpt-oauth" => Some(Self::ChatGptPlan),
            "copilot" | "github-copilot" => Some(Self::Copilot),
            "custom-openai" | "custom" | "openai-compatible" => Some(Self::CustomOpenAi),
            "anthropic" | "claude" => Some(Self::Anthropic),
            "custom-anthropic" | "anthropic-compatible" => Some(Self::CustomAnthropic),
            "ollama" | "ollama-api" | "ollama-cloud" => Some(Self::OllamaCloud),
            "deepseek" => Some(Self::DeepSeek),
            "kimi" => Some(Self::Kimi),
            "perplexity" => Some(Self::Perplexity),
            "gemini" | "google" | "aistudio" => Some(Self::Gemini),
            "xai" | "grok" => Some(Self::Xai),
            "omniroute" => Some(Self::OmniRoute),
            "huggingface" | "hugging-face" | "hf" => Some(Self::HuggingFace),
            "openrouter" | "open-router" => Some(Self::OpenRouter),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Ollama => "ollama-local",
            Self::OpenAi => "chatgpt",
            Self::ChatGptPlan => "chatgpt-plan",
            Self::Copilot => "copilot",
            Self::CustomOpenAi => "custom-openai",
            Self::Anthropic => "anthropic",
            Self::CustomAnthropic => "custom-anthropic",
            Self::OllamaCloud => "ollama",
            Self::DeepSeek => "deepseek",
            Self::Kimi => "kimi",
            Self::Perplexity => "perplexity",
            Self::Gemini => "gemini",
            Self::Xai => "xai",
            Self::OmniRoute => "omniroute",
            Self::HuggingFace => "huggingface",
            Self::OpenRouter => "openrouter",
        }
    }

    pub fn key_variable(self) -> &'static str {
        match self {
            Self::Ollama => "EIRENE_OLLAMA-LOCAL_API_KEY",
            Self::OpenAi => "EIRENE_CHATGPT_API_KEY",
            Self::ChatGptPlan => "EIRENE_CHATGPT_PLAN_API_KEY",
            Self::Copilot => "EIRENE_COPILOT_API_KEY",
            Self::CustomOpenAi => "EIRENE_CUSTOM-OPENAI_API_KEY",
            Self::Anthropic => "EIRENE_ANTHROPIC_API_KEY",
            Self::CustomAnthropic => "EIRENE_CUSTOM-ANTHROPIC_API_KEY",
            Self::OllamaCloud => "EIRENE_OLLAMA_API_KEY",
            Self::DeepSeek => "EIRENE_DEEPSEEK_API_KEY",
            Self::Kimi => "EIRENE_KIMI_API_KEY",
            Self::Perplexity => "EIRENE_PERPLEXITY_API_KEY",
            Self::Gemini => "EIRENE_GEMINI_API_KEY",
            Self::Xai => "EIRENE_XAI_API_KEY",
            Self::OmniRoute => "EIRENE_OMNIROUTE_API_KEY",
            Self::HuggingFace => "EIRENE_HUGGINGFACE_API_KEY",
            Self::OpenRouter => "EIRENE_OPENROUTER_API_KEY",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::OpenAi => "OpenAI (API)",
            Self::ChatGptPlan => "ChatGPT",
            Self::Copilot => "GitHub Copilot",
            Self::CustomOpenAi => "Custom OpenAI-compatible",
            Self::Anthropic => "Anthropic (Claude)",
            Self::CustomAnthropic => "Custom Anthropic-compatible",
            Self::OllamaCloud => "Ollama",
            Self::DeepSeek => "Deepseek (API)",
            Self::Kimi => "Kimi (Moonshot)",
            Self::Perplexity => "Perplexity",
            Self::Gemini => "Google (aistudio)",
            Self::Xai => "xAI (Grok)",
            Self::OmniRoute => "OmniRoute",
            Self::HuggingFace => "Hugging Face",
            Self::OpenRouter => "OpenRouter",
        }
    }

    pub fn uses_anthropic(self) -> bool {
        matches!(self, Self::Anthropic | Self::CustomAnthropic)
    }

    fn uses_ollama(self) -> bool {
        matches!(self, Self::Ollama | Self::OllamaCloud)
    }

    pub fn supports_local_thinking(self) -> bool {
        self == Self::Ollama
    }

    pub fn needs_base_url(self) -> bool {
        matches!(
            self,
            Self::CustomOpenAi | Self::CustomAnthropic | Self::OmniRoute
        )
    }

    #[cfg(unix)]
    pub fn setup_url(self) -> Option<&'static str> {
        match self {
            Self::OmniRoute => Some("http://localhost:20128/v1"),
            _ => None,
        }
    }

    pub fn requires_key(self) -> bool {
        matches!(
            self,
            Self::OpenAi
                | Self::Anthropic
                | Self::OllamaCloud
                | Self::DeepSeek
                | Self::Kimi
                | Self::Perplexity
                | Self::Gemini
                | Self::Xai
                | Self::HuggingFace
                | Self::OpenRouter
        )
    }

    fn fallback_models(self) -> &'static [&'static str] {
        match self {
            Self::OllamaCloud => &[
                "gpt-oss:120b",
                "gpt-oss:20b",
                "deepseek-v3.1:671b",
                "qwen3-coder:480b",
                "kimi-k2:1t",
                "glm-4.6",
                "minimax-m2",
            ],
            Self::DeepSeek => &["deepseek-flash", "deepseek-v4-pro"],
            Self::Kimi => &[
                "kimi-k2-turbo-preview",
                "kimi-k2-0905-preview",
                "kimi-latest",
                "moonshot-v1-128k",
                "moonshot-v1-32k",
                "moonshot-v1-8k",
            ],
            Self::Perplexity => &[
                "sonar",
                "sonar-pro",
                "sonar-reasoning",
                "sonar-reasoning-pro",
                "sonar-deep-research",
            ],
            _ => &[],
        }
    }

    fn url(self, base_url: Option<&str>, endpoint: &str) -> io::Result<String> {
        if self == Self::ChatGptPlan {
            return Ok(format!("{CHATGPT_RESOURCE}{endpoint}"));
        }
        if self == Self::HuggingFace {
            return Ok(format!("https://router.huggingface.co/v1{endpoint}"));
        }
        let host = if self == Self::Ollama {
            match env::var("OLLAMA_HOST") {
                Ok(host) if !host.trim().is_empty() => host,
                Ok(_) | Err(env::VarError::NotPresent) => {
                    base_url.unwrap_or(DEFAULT_HOST).to_owned()
                }
                Err(env::VarError::NotUnicode(_)) => {
                    return Err(io::Error::other("OLLAMA_HOST must be UTF-8"));
                }
            }
        } else {
            let fallback = match self {
                Self::OpenAi => Some("https://api.openai.com/v1"),
                Self::Anthropic => Some("https://api.anthropic.com/v1"),
                Self::OllamaCloud => Some("https://ollama.com"),
                Self::DeepSeek => Some("https://api.deepseek.com/v1"),
                Self::Kimi => Some("https://api.moonshot.ai/v1"),
                Self::Perplexity => Some("https://api.perplexity.ai"),
                Self::Gemini => Some("https://generativelanguage.googleapis.com/v1beta"),
                Self::Xai => Some("https://api.x.ai/v1"),
                Self::OpenRouter => Some("https://openrouter.ai/api/v1"),
                _ => None,
            };
            base_url
                .or(fallback)
                .ok_or_else(|| io::Error::other(format!("set a base_url for {}", self.key())))?
                .to_owned()
        };
        let host = host.trim().trim_end_matches('/');
        let scheme = if host.contains("://") { "" } else { "http://" };
        Ok(format!("{scheme}{host}{endpoint}"))
    }
}

#[derive(Deserialize)]
struct Tags {
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    name: String,
}

pub fn models(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<Vec<String>> {
    discover_models(protocol, base_url, api_key, cancellation).map(|(names, _)| names)
}

pub struct ReasoningOption {
    pub key: String,
    pub label: String,
    pub hint: String,
}

pub fn chatgpt_reasoning_options(catalog: Option<&Value>, model: &str) -> Vec<ReasoningOption> {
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
        if !is_chatgpt_reasoning_effort(effort) || options.iter().any(|option| option.key == effort)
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

pub(crate) fn is_chatgpt_reasoning_effort(effort: &str) -> bool {
    matches!(
        effort,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    )
}

pub fn discover_models(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<(Vec<String>, Option<Value>)> {
    if protocol == Protocol::Copilot {
        return crate::copilot::models(cancellation).map(|names| (names, None));
    }
    if protocol == Protocol::Gemini {
        return gemini_models(base_url, api_key, cancellation).map(|names| (names, None));
    }
    if protocol.uses_anthropic() {
        return anthropic_models(protocol, base_url, api_key, cancellation)
            .map(|names| (names, None));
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
        return Ok((names, None));
    }
    let path = if protocol.uses_ollama() {
        "/api/tags"
    } else if protocol == Protocol::Xai {
        "/language-models"
    } else {
        "/models"
    };
    let plan_key = if protocol == Protocol::ChatGptPlan {
        Some(chatgpt_token(cancellation, Duration::from_secs(15))?)
    } else {
        None
    };
    let api_key = plan_key.as_deref().or(api_key);
    let url = protocol.url(base_url, path)?;
    let mut command = provider_curl(protocol, &url, Some(Duration::from_secs(15)));
    let input = authenticated(&mut command, protocol, api_key, None)?;
    let stdout = buffered(command, input, cancellation).map_err(|error| {
        if protocol == Protocol::ChatGptPlan && error.kind() == io::ErrorKind::TimedOut {
            io::Error::new(io::ErrorKind::TimedOut, "ChatGPT model lookup timed out reaching api.openai.com. Check your network or launch Eirene with HTTPS_PROXY set.")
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
        return xai_models(&response).map(|names| (names, None));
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
        return Ok((names, None));
    }
    let (mut names, metadata) = if protocol.uses_ollama() {
        let tags: Tags = decode(response)?;
        (
            tags.models.into_iter().map(|model| model.name).collect(),
            None,
        )
    } else {
        (
            compatible_model_names(&response),
            (protocol == Protocol::DeepSeek).then_some(response),
        )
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
            None,
        ));
    }
    if protocol.uses_ollama() {
        names.sort_unstable();
    }
    Ok((names, metadata))
}

#[cfg(unix)]
pub struct AccountEndpoint {
    url: &'static str,
    title: &'static str,
    rows: fn(&Value) -> Vec<String>,
}

#[cfg(unix)]
impl AccountEndpoint {
    pub fn from_connection(protocol: Protocol, base_url: Option<&str>) -> Option<Self> {
        let base = protocol.url(base_url, "").ok()?;
        let authority = base
            .strip_prefix("https://")?
            .split(['/', '?', '#'])
            .next()?;
        let host = authority.strip_suffix(":443").unwrap_or(authority);
        let (url, title, rows): (_, _, fn(&Value) -> Vec<String>) =
            match host.to_ascii_lowercase().as_str() {
                "api.deepseek.com" => (
                    "https://api.deepseek.com/user/balance",
                    "DeepSeek account",
                    deepseek_account_rows,
                ),
                "api.moonshot.ai" => (
                    "https://api.moonshot.ai/v1/users/me/balance",
                    "Kimi account",
                    kimi_account_rows,
                ),
                "ollama.com" => (
                    "https://ollama.com/api/balance",
                    "Ollama Cloud account",
                    ollama_account_rows,
                ),
                "openrouter.ai" => (
                    "https://openrouter.ai/api/v1/key",
                    "OpenRouter account",
                    |body| openrouter_account_rows(&body["data"]),
                ),
                _ => return None,
            };
        Some(Self { url, title, rows })
    }

    pub fn fetch(self, api_key: &str, cancellation: &Cancellation) -> (&'static str, Vec<String>) {
        let mut command = curl(self.url, Some(Duration::from_secs(5)));
        let rows = (|| {
            let input =
                authenticated(&mut command, Protocol::CustomOpenAi, Some(api_key), None).ok()?;
            let stdout = buffered(command, input, Some(cancellation)).ok()?;
            let response = parse_response_for(&stdout, self.title).ok()?;
            let rows = (self.rows)(&response);
            (!rows.is_empty()).then_some(rows)
        })();
        (
            self.title,
            rows.unwrap_or_else(|| vec!["Account usage is unavailable".into()]),
        )
    }
}

#[cfg(unix)]
fn kimi_account_rows(account: &Value) -> Vec<String> {
    if account["code"].as_i64() != Some(0) {
        return Vec::new();
    }
    account_money_rows(
        &account["data"],
        "USD",
        &[
            ("available_balance", "Available balance"),
            ("voucher_balance", "Voucher credits"),
            ("cash_balance", "Cash balance"),
        ],
    )
}

#[cfg(unix)]
fn deepseek_account_rows(account: &Value) -> Vec<String> {
    let mut rows = Vec::new();
    for balance in account["balance_infos"].as_array().into_iter().flatten() {
        if let Some(currency @ ("USD" | "CNY")) = balance["currency"].as_str() {
            rows.extend(account_money_rows(
                balance,
                currency,
                &[
                    ("total_balance", "Available balance"),
                    ("granted_balance", "Granted credits"),
                    ("topped_up_balance", "Purchased credits"),
                ],
            ));
        }
    }
    if account["is_available"] == false {
        rows.push("Balance is insufficient for API requests".into());
    }
    rows
}

#[cfg(unix)]
fn account_number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| {
            value
                .as_str()
                .filter(|value| value.len() <= 40)?
                .trim()
                .parse()
                .ok()
        })
        .filter(|amount| amount.is_finite() && amount.abs() < 1e18)
}

#[cfg(unix)]
fn account_money(amount: f64) -> String {
    let formatted = format!("{:.2}", amount.abs());
    let (whole, fraction) = formatted.split_once('.').expect("fixed decimal");
    let grouped = whole
        .as_bytes()
        .rchunks(3)
        .rev()
        .map(|part| std::str::from_utf8(part).expect("decimal digits"))
        .collect::<Vec<_>>()
        .join(",");
    let sign = if amount.is_sign_negative() { "-" } else { "" };
    format!("{sign}{grouped}.{fraction}")
}

#[cfg(unix)]
fn account_money_rows(account: &Value, currency: &str, labels: &[(&str, &str)]) -> Vec<String> {
    labels
        .iter()
        .filter_map(|&(field, label)| {
            let amount = account_number(&account[field])?;
            Some(format!("{label} · {} {currency}", account_money(amount)))
        })
        .collect()
}

#[cfg(unix)]
fn append_account_reset(rows: &mut Vec<String>, value: &Value) {
    if let Some(value) = value.as_str().filter(|value| {
        (10..=40).contains(&value.len())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || b"T:+.Z-".contains(&byte))
    }) {
        rows.push(format!("Resets {value}"));
    }
}

#[cfg(unix)]
fn ollama_account_rows(account: &Value) -> Vec<String> {
    let mut rows = Vec::new();
    let included = &account["included"];
    if let Some(balance) = account_number(&included["balance_usd"]) {
        let total = account_number(&included["allowance_usd"]).map_or_else(String::new, |amount| {
            format!(" / {}", account_money(amount))
        });
        rows.push(format!(
            "Included credits · {}{total} USD left",
            account_money(balance)
        ));
        append_account_reset(&mut rows, &included["period"]["until"]);
    }
    for (window, label) in [("session", "Session"), ("weekly", "Weekly")] {
        let quota = &included[window];
        if let Some(percent) = account_number(&quota["remaining_percent"])
            .filter(|percent| (0.0..=100.0).contains(percent))
        {
            rows.push(format!("{label} allowance · {percent:.1}% left"));
            append_account_reset(&mut rows, &quota["resets_at"]);
        }
    }
    rows.extend(account_money_rows(
        &account["purchased"],
        "USD",
        &[("balance_usd", "Purchased credits")],
    ));
    rows
}

#[cfg(unix)]
fn openrouter_account_rows(account: &Value) -> Vec<String> {
    let mut rows = Vec::new();
    if let Some(free) = account["is_free_tier"].as_bool() {
        rows.push(format!(
            "Account tier · {}",
            if free { "Free" } else { "Paid" }
        ));
    }
    rows.extend(account_money_rows(
        account,
        "USD",
        &[
            ("usage", "Key spend"),
            ("limit", "Key spending limit"),
            ("limit_remaining", "Key budget left"),
        ],
    ));
    let budget = &account["effective_budget"];
    rows.extend(account_money_rows(
        budget,
        "USD",
        &[("remaining_usd", "Effective budget left")],
    ));
    append_account_reset(&mut rows, &budget["resets_at"]);
    let requests = &account["free_model_daily_requests"];
    if let (Some(remaining), Some(limit)) =
        (requests["remaining"].as_u64(), requests["limit"].as_u64())
        && remaining <= limit
    {
        let group = |value: u64| {
            value
                .to_string()
                .as_bytes()
                .rchunks(3)
                .rev()
                .map(|part| std::str::from_utf8(part).expect("decimal digits"))
                .collect::<Vec<_>>()
                .join(",")
        };
        rows.push(format!(
            "Free model requests today · {} / {} left",
            group(remaining),
            group(limit)
        ));
    }
    rows
}

// Keep successful capability probes local to this process and scoped to the endpoint and key.
type ModelMetadata<T> = std::sync::Mutex<Vec<(String, String, Option<[u8; 32]>, Instant, T)>>;
const METADATA_TTL: Duration = Duration::from_secs(300);
// Optional probes have a fallback and should not hold up generation for seconds.
pub(crate) const PROMPT_PROBE_TIMEOUT: Duration = Duration::from_secs(1);

fn cached_metadata<T: Clone>(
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

fn openrouter_catalog(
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

pub(crate) fn openrouter_context(
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: &str,
    cancellation: Option<&Cancellation>,
) -> Option<usize> {
    let catalog =
        openrouter_catalog(base_url, api_key, cancellation, Duration::from_secs(3)).ok()?;
    let model = model
        .strip_suffix(":nitro")
        .or_else(|| model.strip_suffix(":floor"))
        .unwrap_or(model);
    catalog["data"]
        .as_array()?
        .iter()
        .find(|item| item["id"] == model)?["context_length"]
        .as_u64()
        .and_then(|limit| usize::try_from(limit).ok())
        .filter(|limit| *limit > 0)
}

pub fn deepseek_levels(
    base_url: Option<&str>,
    key: Option<&str>,
    model: &str,
    cancellation: Option<&Cancellation>,
    timeout: Duration,
) -> io::Result<Vec<&'static str>> {
    static LEVELS: ModelMetadata<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let endpoint = Protocol::DeepSeek.url(base_url, "/models")?;
    cached_metadata(&LEVELS, &endpoint, model, key, || {
        let response = catalog_page(
            Protocol::DeepSeek,
            base_url,
            "/models",
            key,
            cancellation,
            true,
            timeout,
        )?;
        Ok(deepseek_catalog_levels(
            match &response {
                CatalogPage::Data(response) => Some(response),
                _ => None,
            },
            model,
        ))
    })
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

enum CatalogPage {
    Data(Value),
    End,
    Unavailable,
}

fn catalog_page(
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
        Err(error) if has_fallback && error.kind() == io::ErrorKind::Other => {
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

fn anthropic_models(
    protocol: Protocol,
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<Vec<String>> {
    const FALLBACK: &[&str] = &[
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5-2",
    ];
    let has_fallback = protocol == Protocol::Anthropic;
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
        names.extend(
            response["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|model| {
                    model["id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                }),
        );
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
        return Ok(FALLBACK.iter().map(|name| (*name).to_owned()).collect());
    }
    if names.is_empty() {
        return Err(io::Error::other(format!(
            "{} did not return a model list",
            protocol.label()
        )));
    }
    Ok(names.into_iter().rev().collect())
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

fn xai_models(response: &Value) -> io::Result<Vec<String>> {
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

fn gemini_models(
    base_url: Option<&str>,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<Vec<String>> {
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
        return Ok([
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
            "gemini-2.0-flash",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect());
    }
    Ok(names.into_iter().collect())
}

pub(crate) fn percent_encode(value: &str) -> String {
    use std::fmt::Write as _;
    let mut result = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            result.push(char::from(byte));
        } else {
            let _ = write!(result, "%{byte:02X}");
        }
    }
    result
}

pub(crate) fn advertised_context(
    base_url: Option<&str>,
    model: &str,
    timeout: Duration,
    api_key: Option<&str>,
    cancellation: Option<&Cancellation>,
) -> io::Result<Option<u32>> {
    static CONTEXT_LIMITS: ModelMetadata<Option<u32>> = std::sync::Mutex::new(Vec::new());
    let endpoint = Protocol::Ollama.url(base_url, "/api/show")?;
    cached_metadata(&CONTEXT_LIMITS, &endpoint, model, api_key, || {
        let request = json!({"model": model}).to_string();
        let mut command = curl(&endpoint, Some(timeout));
        let input = authenticated(&mut command, Protocol::Ollama, api_key, Some(&request))?;
        if input.is_none() {
            command.args([
                "--header",
                "Content-Type: application/json",
                "--data-raw",
                &request,
            ]);
        }
        let stdout = buffered(command, input, cancellation)?;
        Ok(context_limit(&parse_response(&stdout)?))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestEncoding {
    Gzip,
    Zstd,
}

impl RequestEncoding {
    fn select(
        protocol: Protocol,
        url: &str,
        config: Option<&crate::config::Config>,
    ) -> Option<Self> {
        match config.and_then(|config| {
            config.setting("providers")[protocol.key()]["request_compression"].as_str()
        }) {
            Some("gzip") => Some(Self::Gzip),
            Some("zstd" | "zst") => Some(Self::Zstd),
            Some("off" | "identity") => None,
            _ if protocol == Protocol::Anthropic
                && official_endpoint(Some(url), "api.anthropic.com") =>
            {
                Some(Self::Gzip)
            }
            _ if protocol == Protocol::OpenAi
                && official_endpoint(Some(url), "api.openai.com")
                && url.ends_with("/responses") =>
            {
                Some(Self::Zstd)
            }
            _ if protocol == Protocol::Ollama => Some(Self::Zstd),
            _ => None,
        }
    }

    fn header(self) -> &'static str {
        match self {
            Self::Gzip => "Content-Encoding: gzip",
            Self::Zstd => "Content-Encoding: zstd",
        }
    }

    fn encode(self, body: &[u8]) -> io::Result<Option<Vec<u8>>> {
        if body.len() < 1024 || body.len() > 8 * 1024 * 1024 {
            return Ok(None);
        }
        let encoded = match self {
            Self::Gzip => {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                encoder.write_all(body)?;
                encoder.finish()?
            }
            Self::Zstd => zstd::bulk::compress(body, 1)?,
        };
        // Some zstd endpoints reject a decompression ratio above 100:1.
        Ok((encoded.len() + 64 < body.len()
            && (self != Self::Zstd || body.len() <= encoded.len() * 100))
            .then_some(encoded))
    }
}

struct RequestBodyFile(std::path::PathBuf);

impl RequestBodyFile {
    fn create(bytes: &[u8]) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("eirene-upload-{}.tmp", uuid::Uuid::new_v4()));
        let mut file = crate::storage::private_file()
            .create_new(true)
            .open(&path)?;
        let file_path = Self(path);
        let result = file.write_all(bytes);
        drop(file);
        result?;
        Ok(file_path)
    }
}

impl Drop for RequestBodyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn authenticated(
    command: &mut Command,
    protocol: Protocol,
    api_key: Option<&str>,
    body: Option<&str>,
) -> io::Result<Option<String>> {
    command
        .env_remove("XAI_API_KEY")
        .env_remove("HF_TOKEN")
        .env_remove("OPENROUTER_API_KEY");
    for protocol in Protocol::SUPPORTED {
        command.env_remove(protocol.key_variable());
    }
    if protocol.uses_anthropic() {
        command.args(["--header", "anthropic-version: 2023-06-01"]);
    }
    let Some(key) = api_key else { return Ok(None) };
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(io::Error::other("invalid characters in provider API key"));
    }
    // Curl reads the private headers and optional JSON body from its stdin config.
    // Its executable arguments contain only the transport settings and endpoint.
    command.args(["--config", "-"]).stdin(Stdio::piped());
    let header = if protocol.uses_anthropic() {
        "x-api-key: "
    } else if protocol == Protocol::Gemini {
        "x-goog-api-key: "
    } else {
        "Authorization: Bearer "
    };
    let mut input = String::with_capacity(key.len() + body.map_or(0, str::len) + 128);
    input.push_str("header = \"");
    input.push_str(header);
    append_config_value(&mut input, key);
    input.push_str("\"\n");
    if let Some(body) = body {
        input.push_str("header = \"Content-Type: application/json\"\ndata-binary = \"");
        append_config_value(&mut input, body);
        input.push_str("\"\n");
    }
    Ok(Some(input))
}

fn redact_error(error: io::Error, api_key: Option<&str>) -> io::Error {
    let Some(key) = api_key else { return error };
    let escaped = key.escape_debug().to_string();
    let message = error
        .to_string()
        .replace(&escaped, "[redacted]")
        .replace(key, "[redacted]");
    io::Error::new(error.kind(), message)
}

fn append_config_value(output: &mut String, value: &str) {
    let mut offset = 0;
    for (index, _) in value.match_indices(['\\', '"']) {
        output.push_str(&value[offset..index]);
        output.push('\\');
        offset = index;
    }
    output.push_str(&value[offset..]);
}

fn buffered(
    mut command: Command,
    input: Option<String>,
    cancellation: Option<&Cancellation>,
) -> io::Result<Vec<u8>> {
    if input.is_some() || cancellation.is_some() {
        let mut child = command.stderr(Stdio::null()).spawn()?;
        let mut pipe = child.stdout.take().expect("curl stdout is piped");
        let stdin = child.stdin.take();
        let read = move || {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                stdin.write_all(input.as_bytes())?;
            }
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        let (content, status) = finish_transfer(child, cancellation, read)?;
        if status.code() == Some(28) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Provider connection timed out (curl 28)",
            ));
        }
        if !status.success() {
            return Err(io::Error::other(format!(
                "provider request failed ({status})"
            )));
        }
        return content;
    }
    let output = command.output()?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "provider request failed: {}",
            detail.trim().escape_debug()
        )));
    }
    Ok(output.stdout)
}

fn context_limit(body: &Value) -> Option<u32> {
    body["model_info"]
        .as_object()?
        .iter()
        .filter(|(key, _)| key.ends_with(".context_length"))
        .filter_map(|(_, value)| u32::try_from(value.as_u64()?).ok())
        .filter(|limit| *limit > 0)
        .min()
}

fn deadline_error(seconds: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("run exceeded {seconds}s and was stopped"),
    )
}

pub(crate) fn token_budget_reached(limit: Option<u32>, usage: &Usage) -> bool {
    limit.is_some_and(|budget| {
        usage.input_tokens.saturating_add(usage.output_tokens) >= u64::from(budget)
    })
}

#[derive(Default)]
pub struct Usage {
    pub truncated: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub invalid_tool_calls: u64,
    pub rate_limits: Vec<String>,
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

    fn request_value(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Low => Some("low"),
            Self::High => Some("high"),
            Self::Max => Some("max"),
        }
    }
}

pub type AskUser<'a> = &'a dyn Fn(&str, Vec<String>, bool) -> io::Result<Option<String>>;

#[derive(serde::Serialize)]
pub struct ToolResult {
    pub output: String,
    pub error: bool,
    pub image: Option<Value>,
}

impl ToolResult {
    fn invalid(output: &str) -> Self {
        Self {
            output: output.to_owned(),
            error: true,
            image: None,
        }
    }
}

pub type ToolCall<'a> = &'a dyn Fn(&str, &Value) -> io::Result<ToolResult>;

pub struct ResponseTools<'a> {
    pub specs: &'a [Value],
    pub call: ToolCall<'a>,
    pub background: &'a dyn Fn() -> io::Result<Option<String>>,
}

#[derive(Clone, Copy, Default)]
pub struct PromptOptions<'a> {
    pub session_id: Option<&'a str>,
    pub config: Option<&'a crate::config::Config>,
    pub ask_user: Option<AskUser<'a>>,
    pub user_wait: Option<&'a crate::turn::UserWait>,
    pub response_tools: Option<&'a ResponseTools<'a>>,
    pub project_notes: Option<&'a str>,
    pub system_override: Option<&'a str>,
    pub attachment_manifest: Option<&'a str>,
    pub protocol: Protocol,
    pub timeout: Option<u32>,
    pub max_tokens: Option<u32>,
    pub max_steps: Option<u32>,
    pub token_budget: Option<u32>,
    pub context_resolved: bool,
    pub context_tokens: Option<u32>,
    pub think: Option<bool>,
    pub deepseek_effort: Option<DeepSeekEffort>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FastTier {
    Anthropic { beta: bool },
    Priority(String),
    Copilot,
    OpenRouterLatency,
}

fn official_endpoint(endpoint: Option<&str>, host: &str) -> bool {
    endpoint.is_none_or(|url| {
        url.trim()
            .strip_prefix("https://")
            .and_then(|url| url.split(['/', '?', '#']).next())
            .is_some_and(|authority| authority.eq_ignore_ascii_case(host))
    })
}

pub fn fast_tier(
    protocol: Protocol,
    endpoint: Option<&str>,
    model: &str,
    cancellation: Option<&Cancellation>,
) -> io::Result<Option<FastTier>> {
    let model_key = model.trim().to_ascii_lowercase();
    let tier = match protocol {
        Protocol::OpenRouter if !model_key.is_empty() => Some(FastTier::OpenRouterLatency),
        Protocol::Copilot if model_key == "auto" => Some(FastTier::Copilot),
        Protocol::Anthropic if official_endpoint(endpoint, "api.anthropic.com") => {
            let name = model_key.strip_prefix("claude-").unwrap_or(&model_key);
            ["opus-5-5", "opus-5", "opus-4-8"]
                .into_iter()
                .find(|base| {
                    name == *base
                        || name
                            .strip_prefix(base)
                            .and_then(|tail| tail.strip_prefix('-'))
                            .is_some_and(|date| {
                                date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit())
                            })
                })
                .map(|name| FastTier::Anthropic {
                    beta: name != "opus-5-5",
                })
        }
        Protocol::OpenAi if official_endpoint(endpoint, "api.openai.com") => {
            ["gpt-4.1", "gpt-4o", "gpt-5", "gpt-6", "o3", "o4-mini"]
                .into_iter()
                .any(|base| {
                    model_key
                        .strip_prefix(base)
                        .is_some_and(|tail| tail.is_empty() || tail.starts_with(['-', '.']))
                })
                .then(|| FastTier::Priority("priority".into()))
        }
        Protocol::ChatGptPlan => {
            let timeout = Duration::from_secs(15);
            let key = chatgpt_token(cancellation, timeout)?;
            chatgpt_fast_tier(model, &key, timeout, cancellation)?.map(FastTier::Priority)
        }
        _ => None,
    };
    Ok(tier)
}

fn chatgpt_fast_tier(
    model: &str,
    key: &str,
    timeout: Duration,
    cancellation: Option<&Cancellation>,
) -> io::Result<Option<String>> {
    use std::collections::HashMap;
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::sync::Mutex;
    type Catalog = (u64, Instant, HashMap<String, String>);
    static CATALOG: Mutex<Option<Catalog>> = Mutex::new(None);
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let fingerprint = hasher.finish();
    if let Some((_, _, tiers)) = CATALOG
        .lock()
        .map_err(|error| io::Error::other(error.to_string()))?
        .as_ref()
        .filter(|(account, checked, _)| {
            *account == fingerprint && checked.elapsed() < Duration::from_secs(300)
        })
    {
        return Ok(tiers.get(model).cloned());
    }

    let url = Protocol::ChatGptPlan.url(None, "/models")?;
    let mut command = provider_curl(Protocol::ChatGptPlan, &url, Some(timeout));
    let input = authenticated(&mut command, Protocol::ChatGptPlan, Some(key), None)?;
    let stdout = buffered(command, input, cancellation)?;
    let response = parse_response_for(&stdout, Protocol::ChatGptPlan.label())
        .map_err(|error| redact_error(error, Some(key)))?;
    let tiers: HashMap<_, _> = response["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let slug = row["slug"].as_str()?;
            let tier = row["service_tiers"].as_array()?.iter().find_map(|tier| {
                let id = tier.as_str().or_else(|| tier["id"].as_str())?;
                let name = tier["name"].as_str().unwrap_or(id);
                (!id.is_empty()
                    && (name.eq_ignore_ascii_case("fast")
                        || id.eq_ignore_ascii_case("fast")
                        || id.eq_ignore_ascii_case("priority")))
                .then_some(id)
            })?;
            Some((slug.to_owned(), tier.to_owned()))
        })
        .collect();
    let tier = tiers.get(model).cloned();
    *CATALOG
        .lock()
        .map_err(|error| io::Error::other(error.to_string()))? =
        Some((fingerprint, Instant::now(), tiers));
    Ok(tier)
}

static ANTHROPIC_FAST_COOLDOWN: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

pub fn anthropic_fast_cooling() -> bool {
    ANTHROPIC_FAST_COOLDOWN
        .lock()
        .is_ok_and(|deadline| deadline.is_some_and(|deadline| Instant::now() < deadline))
}

pub fn prompt(
    base_url: Option<&str>,
    model: &str,
    api_key: Option<&str>,
    messages: &[TranscriptMessage],
    options: PromptOptions<'_>,
    cancellation: Option<&Cancellation>,
    on_text: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Usage> {
    let started = Instant::now();
    let previously_waited = options
        .user_wait
        .map_or(Duration::ZERO, crate::turn::UserWait::elapsed);
    let elapsed = || {
        let wall_time = started.elapsed();
        options.user_wait.map_or(wall_time, |clock| {
            clock.active_time(wall_time, previously_waited)
        })
    };
    let deadline = options
        .timeout
        .map(|seconds| Duration::from_secs(u64::from(seconds)));
    let protocol = options.protocol;
    if let Some(cancellation) = cancellation {
        cancellation.check()?;
    }
    let fallback_config = options.config.is_none().then(crate::config::Config::load);
    let config = options
        .config
        .or_else(|| fallback_config.as_ref()?.as_ref().ok());
    let plan_key = if protocol == Protocol::ChatGptPlan {
        let budget = deadline
            .unwrap_or(Duration::from_secs(15))
            .min(Duration::from_secs(15));
        Some(chatgpt_token(cancellation, budget)?)
    } else {
        None
    };
    let fast = config.filter(|config| config.fast_mode()).and_then(|_| {
        if let Some(key) = &plan_key {
            let time = deadline.map_or(PROMPT_PROBE_TIMEOUT, |duration| {
                duration.saturating_sub(elapsed()).min(PROMPT_PROBE_TIMEOUT)
            });
            if time < Duration::from_millis(1) {
                return None;
            }
            chatgpt_fast_tier(model, key, time, cancellation)
                .ok()
                .flatten()
                .map(FastTier::Priority)
        } else {
            fast_tier(protocol, base_url, model, cancellation)
                .ok()
                .flatten()
        }
    });
    if protocol == Protocol::DeepSeek
        && let Some(level) = options
            .deepseek_effort
            .and_then(DeepSeekEffort::request_value)
    {
        let timeout = Duration::from_secs(15).min(deadline.unwrap_or(Duration::MAX));
        let supported = deepseek_levels(base_url, api_key, model, cancellation, timeout)?;
        if !supported.contains(&level) {
            return Err(io::Error::other(format!(
                "{model} no longer supports {level:?} thinking effort; select it again with /model"
            )));
        }
    }
    let mut history = chat_messages(messages);
    if let Some(files) = options.attachment_manifest
        && let Some(message) = history.last_mut()
    {
        message.content.push_str(files);
    }
    if let Some(system) = options.system_override {
        if let Some(first) = history.first_mut().filter(|row| row.role == "system") {
            first.content = system.to_owned();
        } else {
            history.insert(
                0,
                TranscriptMessage {
                    role: "system",
                    content: system.to_owned(),
                },
            );
        }
    }

    if let Some(notes) = options.project_notes {
        match history.first_mut() {
            Some(system) if system.role == "system" => {
                system.content.push_str("\n\n");
                system.content.push_str(notes);
            }
            _ => history.insert(
                0,
                TranscriptMessage {
                    role: "system",
                    content: notes.to_owned(),
                },
            ),
        }
    }
    if protocol == Protocol::Copilot {
        let remaining = deadline.map_or(Duration::from_secs(300), |duration| {
            duration.saturating_sub(elapsed())
        });
        return crate::copilot::prompt(
            model,
            &history,
            remaining,
            cancellation,
            options,
            copilot_capi(config, model, fast == Some(FastTier::Copilot)),
            on_text,
        );
    }
    let openai_responses = protocol == Protocol::OpenAi
        && config
            .is_some_and(|config| config.setting("providers")["chatgpt"]["api"] == "responses");
    let responses = openai_responses || matches!(protocol, Protocol::Xai | Protocol::ChatGptPlan);
    let system = if (protocol.uses_anthropic() || responses || protocol == Protocol::Gemini)
        && history
            .first()
            .is_some_and(|message| message.role == "system")
    {
        Some(history.remove(0).content)
    } else {
        None
    };
    let mut body = if responses {
        let input: Vec<_> = history.iter().map(|message| json!({
            "type": "message",
            "role": message.role,
            "content": [{
                "type": if message.role == "assistant" { "output_text" } else { "input_text" },
                "text": message.content,
            }],
        })).collect();
        let mut body = json!({
            "model": model, "input": input, "stream": true, "store": false,
            "max_output_tokens": options.max_tokens.unwrap_or(16_384),
        });
        if protocol == Protocol::ChatGptPlan {
            body.as_object_mut()
                .expect("Responses payload")
                .remove("max_output_tokens");
            if let Some(effort) = config
                .and_then(|config| config.reasoning_effort(protocol, model))
                .filter(|effort| is_chatgpt_reasoning_effort(effort))
            {
                body["reasoning"] = json!({"effort": effort});
            }
        }
        if protocol == Protocol::ChatGptPlan || openai_responses {
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
        if let Some(system) = system {
            body["instructions"] = json!(system);
        }
        body
    } else if protocol == Protocol::Gemini {
        let contents: Vec<_> = history
            .iter()
            .map(|message| {
                json!({
                    "role": if message.role == "assistant" { "model" } else { "user" },
                    "parts": [{"text": message.content}],
                })
            })
            .collect();
        let mut body = json!({
            "contents": contents,
            "generationConfig": {"maxOutputTokens": options.max_tokens.unwrap_or(16_384)},
        });
        if let Some(system) = system {
            body["systemInstruction"] = json!({"parts": [{"text": system}]});
        }
        body
    } else {
        let mut body = json!({"model": model, "messages": history, "stream": true});
        if protocol.uses_anthropic() {
            body["max_tokens"] = json!(options.max_tokens.unwrap_or(16_384));
            if let Some(system) = system {
                body["system"] = if protocol == Protocol::Anthropic
                    && official_endpoint(base_url, "api.anthropic.com")
                    && (options.response_tools.is_some() || messages.len() > 1)
                {
                    json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}])
                } else {
                    json!(system)
                };
            }
        } else if !protocol.uses_ollama() {
            if matches!(
                protocol,
                Protocol::OpenAi | Protocol::DeepSeek | Protocol::Kimi | Protocol::HuggingFace
            ) {
                body["stream_options"] = json!({"include_usage": true});
            }
            if let Some(max_tokens) = options.max_tokens {
                let field = if protocol == Protocol::OpenAi {
                    "max_completion_tokens"
                } else {
                    "max_tokens"
                };
                body[field] = json!(max_tokens);
            }
        } else if let Some(max_tokens) = options.max_tokens {
            body["options"]["num_predict"] = json!(max_tokens);
        }
        body
    };
    if protocol == Protocol::OpenAi
        && official_endpoint(base_url, "api.openai.com")
        && let Some(id) = options
            .session_id
            .and_then(|id| uuid::Uuid::try_parse(id).ok())
    {
        body["prompt_cache_key"] = json!(id.to_string());
    }
    if protocol == Protocol::DeepSeek {
        body["max_tokens"] = json!(options.max_tokens.unwrap_or(16_384).min(393_216));
        if let Some(messages) = body["messages"].as_array_mut() {
            for message in messages
                .iter_mut()
                .filter(|message| message["role"] == "assistant")
            {
                message["reasoning_content"] = json!("");
            }
        }
        if let Some(effort) = options.deepseek_effort {
            if let Some(level) = effort.request_value() {
                body["thinking"] = json!({"type": "enabled"});
                body["reasoning_effort"] = json!(level);
            } else {
                body["thinking"] = json!({"type": "disabled"});
            }
        }
    }
    if let Some(context_tokens) = options.context_tokens {
        let show_timeout = PROMPT_PROBE_TIMEOUT.min(deadline.unwrap_or(Duration::MAX));
        let limit = (!options.context_resolved)
            .then(|| {
                advertised_context(base_url, model, show_timeout, api_key, cancellation)
                    .ok()
                    .flatten()
            })
            .flatten();
        body["options"]["num_ctx"] = json!(limit.map_or(context_tokens, |n| n.min(context_tokens)));
    }
    if let (Protocol::Ollama, Some(think)) = (protocol, options.think) {
        body["think"] = json!(think);
    }
    match &fast {
        Some(FastTier::Anthropic { .. }) => body["speed"] = json!("fast"),
        Some(FastTier::Priority(tier)) => body["service_tier"] = json!(tier),
        Some(FastTier::OpenRouterLatency) => body["provider"]["sort"] = json!("latency"),
        _ => {}
    }
    if protocol == Protocol::OpenRouter {
        if let Some(id) = options
            .session_id
            .filter(|id| !id.is_empty() && id.len() <= 128)
        {
            let suffix = if fast == Some(FastTier::OpenRouterLatency) {
                "-fast"
            } else {
                ""
            };
            if id.len() + suffix.len() <= 128 {
                body["session_id"] = json!(format!("{id}{suffix}"));
            }
        }
        if model.starts_with("anthropic/claude") {
            body["cache_control"] = json!({"type": "ephemeral"});
        }
    }
    let api_key = plan_key.as_deref().or(api_key);
    let chat_timeout = if let (Some(seconds), Some(deadline)) = (options.timeout, deadline) {
        let remaining = deadline.saturating_sub(elapsed());
        if remaining < Duration::from_millis(1) {
            return Err(deadline_error(seconds));
        }
        Some(remaining)
    } else {
        deadline
    };
    if let Some(cancellation) = cancellation {
        cancellation.check()?;
    }
    let gemini_path;
    let path = match protocol {
        provider if provider.uses_ollama() => "/api/chat",
        provider if provider.uses_anthropic() => "/messages",
        Protocol::Gemini => {
            let model = model.strip_prefix("models/").unwrap_or(model);
            gemini_path = format!(
                "/models/{}:streamGenerateContent?alt=sse",
                percent_encode(model)
            );
            &gemini_path
        }
        _ if responses => "/responses",
        _ => "/chat/completions",
    };
    let url = protocol.url(base_url, path)?;
    let mut on_text = on_text;
    let encoding = std::cell::Cell::new(RequestEncoding::select(protocol, &url, config));
    let transfer_request =
        |body: &Value,
         compress: Option<RequestEncoding>,
         on_text: &mut dyn FnMut(&str) -> io::Result<()>| {
            let remaining = deadline.map(|limit| limit.saturating_sub(elapsed()));
            if let Some(seconds) = options.timeout
                && remaining == Some(Duration::ZERO)
            {
                return Err(deadline_error(seconds));
            }
            let timeout = match (chat_timeout, remaining) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let mut command = provider_curl(protocol, &url, timeout);
            if protocol == Protocol::HuggingFace
                && let Some(id) = options
                    .session_id
                    .and_then(|id| uuid::Uuid::try_parse(id).ok())
            {
                command.args(["--header", &format!("X-HF-Session-Id: {id}")]);
            }
            if matches!(fast, Some(FastTier::Anthropic { beta: true })) && body["speed"] == "fast" {
                command.args(["--header", "anthropic-beta: fast-mode-2026-02-01"]);
            }
            static FORMAT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
                let mut write_out = "\nHTTP_STATUS=%{http_code}".to_owned();
                for (kind, _) in RATE_LIMIT_KINDS {
                    for (remaining, limit) in rate_header_pairs(kind) {
                        for name in [remaining, limit] {
                            write_out.push_str(&format!("\nRATE_HEADER {name}=%header{{{name}}}"));
                        }
                    }
                }
                write_out
            });
            command.args(["--no-buffer", "--write-out", FORMAT.as_str()]);
            let body = body.to_string();
            let compressed = compress
                .map(|encoding| encoding.encode(body.as_bytes()))
                .transpose()?
                .flatten();
            let sent_compressed = compressed.is_some();
            let compressed_file = if api_key.is_some() {
                compressed
                    .as_deref()
                    .map(RequestBodyFile::create)
                    .transpose()?
            } else {
                None
            };
            let auth_body = compressed.is_none().then_some(body.as_str());
            let input = authenticated(&mut command, protocol, api_key, auth_body)?;
            let input = if let (Some(encoding), Some(compressed)) = (compress, compressed) {
                command.args([
                    "--header",
                    "Content-Type: application/json",
                    "--header",
                    encoding.header(),
                ]);
                command.arg("--data-binary");
                if let Some(file) = &compressed_file {
                    let mut argument = std::ffi::OsString::from("@");
                    argument.push(&file.0);
                    command.arg(argument);
                    input.unwrap_or_default().into_bytes()
                } else {
                    command.arg("@-");
                    compressed
                }
            } else if let Some(config) = input {
                config.into_bytes()
            } else {
                command.args([
                    "--header",
                    "Content-Type: application/json",
                    "--data-binary",
                    "@-",
                ]);
                body.as_bytes().to_vec()
            };
            let mut child = command
                .stdin(Stdio::piped())
                .stderr(if cancellation.is_some() || api_key.is_some() {
                    Stdio::null()
                } else {
                    Stdio::inherit()
                })
                .spawn()
                .map_err(|error| {
                    io::Error::other(format!("could not start provider transport: {error}"))
                })?;
            let mut pipe = child.stdin.take().expect("curl stdin is piped");
            let reader = BufReader::new(child.stdout.take().expect("curl stdout is piped"));
            let transfer = move || {
                pipe.write_all(&input)?;
                drop(pipe);
                read_provider_stream_with_shape(reader, protocol, responses, on_text)
            };
            let (result, status) = finish_transfer(child, cancellation, transfer)?;
            if status.code() == Some(28) {
                if let (Some(seconds), Some(deadline)) = (options.timeout, deadline)
                    && elapsed() >= deadline
                {
                    return Err(deadline_error(seconds));
                }
                return Err(io::Error::other(format!(
                    "timed out connecting to {}",
                    protocol.label()
                )));
            }
            Ok::<_, io::Error>((result?, status, sent_compressed))
        };
    let send_request = |body: &Value, on_text: &mut dyn FnMut(&str) -> io::Result<()>| {
        let preference = encoding.get();
        let (stream, status, sent_compressed) = transfer_request(body, preference, on_text)?;
        let rejected_encoding = matches!(stream.status, Some(415))
            || stream.status == Some(400)
                && stream.provider_error.as_deref().is_some_and(|error| {
                    let error = error.to_ascii_lowercase();
                    error.contains("unsupported content encoding")
                        || error.contains("content-encoding")
                        || protocol == Protocol::Ollama
                            && error
                                .contains("invalid character '(' looking for beginning of value")
                });
        if sent_compressed
            && rejected_encoding
            && stream.text.is_empty()
            && stream.response_items.is_empty()
        {
            encoding.set(None);
            transfer_request(body, None, on_text).map(|(stream, status, _)| (stream, status))
        } else {
            Ok((stream, status))
        }
    };
    let request = |body: &Value, on_text: &mut dyn FnMut(&str) -> io::Result<()>| {
        let standard = || {
            let mut body = body.clone();
            body.as_object_mut()
                .expect("prompt body is an object")
                .remove("speed");
            body
        };
        let (stream, status) = if body["speed"] == "fast" && anthropic_fast_cooling() {
            send_request(&standard(), on_text)?
        } else {
            let (stream, status) = send_request(body, on_text)?;
            if body["speed"] == "fast"
                && matches!(stream.status, Some(429 | 529))
                && stream.text.is_empty()
            {
                if let Ok(mut deadline) = ANTHROPIC_FAST_COOLDOWN.lock() {
                    *deadline = Some(Instant::now() + Duration::from_secs(60));
                }
                send_request(&standard(), on_text)?
            } else {
                (stream, status)
            }
        };
        stream
            .check_for(protocol, &url)
            .map_err(|error| redact_error(error, api_key))?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "provider request failed ({status})"
            )));
        }
        Ok::<StreamEnd, io::Error>(stream)
    };
    let Some(tools) = options.response_tools else {
        let mut usage = request(&body, &mut on_text)?.usage;
        usage.truncated |= token_budget_reached(options.token_budget, &usage);
        return Ok(usage);
    };
    let mut declarations: Vec<_> = tools.specs.iter().map(|spec| {
        if responses {
            json!({"type": "function", "name": spec["name"], "description": spec["description"],
                "parameters": spec["parameters"], "strict": false})
        } else if protocol.uses_anthropic() {
            json!({"name": spec["name"], "description": spec["description"], "input_schema": spec["parameters"]})
        } else if protocol == Protocol::Gemini {
            json!({"name": spec["name"], "description": spec["description"], "parametersJsonSchema": spec["parameters"]})
        } else {
            json!({"type": "function", "function": spec})
        }
    }).collect();
    if matches!(
        protocol,
        Protocol::OpenAi | Protocol::Anthropic | Protocol::HuggingFace | Protocol::OpenRouter
    ) {
        // Keep the tool prefix stable when available connectors enumerate tools in a different order.
        fn name(value: &Value) -> &str {
            value["name"]
                .as_str()
                .or_else(|| value["function"]["name"].as_str())
                .unwrap_or_default()
        }
        declarations.sort_by(|left, right| name(left).cmp(name(right)));
    }
    if matches!(protocol, Protocol::HuggingFace | Protocol::OpenRouter) {
        body["tool_choice"] = json!("auto");
    }
    body["tools"] = if protocol == Protocol::Gemini {
        json!([{"functionDeclarations": declarations}])
    } else {
        json!(declarations)
    };

    let mut usage = Usage::default();
    for round in 0..options.max_steps.unwrap_or(64) {
        if round > 0
            && let Some(budget) = options.token_budget
        {
            let spent = usage.input_tokens.saturating_add(usage.output_tokens);
            let remaining = u64::from(budget).saturating_sub(spent);
            if protocol == Protocol::ChatGptPlan {
                // Subscription Responses rejects a configurable maximum output.
            } else if protocol == Protocol::Gemini {
                body["generationConfig"]["maxOutputTokens"] = json!(remaining);
            } else if protocol.uses_ollama() {
                body["options"]["num_predict"] = json!(remaining);
            } else if responses {
                body["max_output_tokens"] = json!(remaining);
            } else if protocol == Protocol::OpenAi {
                body["max_completion_tokens"] = json!(remaining);
            } else {
                body["max_tokens"] = json!(remaining.min(if protocol == Protocol::DeepSeek {
                    393_216
                } else {
                    u64::MAX
                }));
            }
        }
        let stream = request(&body, &mut on_text)?;
        usage.input_tokens = usage.input_tokens.saturating_add(stream.usage.input_tokens);
        usage.output_tokens = usage
            .output_tokens
            .saturating_add(stream.usage.output_tokens);
        usage.cached_input_tokens = usage
            .cached_input_tokens
            .saturating_add(stream.usage.cached_input_tokens);
        usage.rate_limits = stream.usage.rate_limits;
        usage.truncated |= stream.usage.truncated;
        if token_budget_reached(options.token_budget, &usage) {
            usage.truncated = true;
            return Ok(usage);
        }
        if stream.usage.truncated {
            return Ok(usage);
        }
        let mut results = Vec::new();
        let mut images = Vec::new();
        let mut call_ids = std::collections::HashSet::new();
        for (index, item) in stream.response_items.iter().enumerate() {
            let (field, id) = if responses && item["type"] == "function_call" {
                (item, &item["call_id"])
            } else if protocol.uses_anthropic() && item["type"] == "tool_use" {
                (item, &item["id"])
            } else if protocol == Protocol::Gemini && item["functionCall"].is_object() {
                (&item["functionCall"], &item["functionCall"]["id"])
            } else if item["function"].is_object() {
                (&item["function"], &item["id"])
            } else {
                continue;
            };
            let name = field["name"]
                .as_str()
                .ok_or_else(|| io::Error::other("missing tool name"))?;
            let id = id
                .as_str()
                .map_or_else(|| format!("call_{index}"), str::to_owned);
            if !call_ids.insert(id.clone()) {
                continue;
            }
            let raw = ["arguments", "input", "args"]
                .iter()
                .find_map(|key| field.get(key));
            let output = match tools.specs.iter().find(|spec| spec["name"] == name) {
                Some(spec) => match decode_tool_arguments(raw, &spec["parameters"]) {
                    Ok(arguments) => {
                        if let Some(cancellation) = cancellation {
                            cancellation.check()?;
                        }
                        (tools.call)(name, &arguments)?
                    }
                    Err(error) => {
                        usage.invalid_tool_calls += 1;
                        ToolResult::invalid(&error)
                    }
                },
                None => {
                    ToolResult::invalid("Tool unavailable; choose a tool from the current catalog")
                }
            };
            let ToolResult {
                output,
                error,
                image,
            } = output;
            if let Some(image) = image {
                images.push(image);
            }
            results.push(if responses {
                json!({"type": "function_call_output", "call_id": id, "output": output})
            } else if protocol.uses_anthropic() {
                json!({"type": "tool_result", "tool_use_id": id, "content": output, "is_error": error})
            } else if protocol == Protocol::Gemini {
                let mut reply = json!({"name": name, "response": {"output": output}});
                if field["id"].is_string() {
                    reply["id"] = json!(id);
                }
                json!({"functionResponse": reply})
            } else if protocol.uses_ollama() {
                json!({"role": "tool", "tool_name": name, "content": output})
            } else {
                json!({"role": "tool", "tool_call_id": id, "content": output})
            });
        }
        if results.is_empty() {
            let Some(completion) = (tools.background)()? else {
                return Ok(usage);
            };
            if responses {
                let input = body["input"]
                    .as_array_mut()
                    .expect("Responses input is an array");
                input.extend(stream.response_items);
                input.push(json!({"role": "user", "content": completion}));
            } else if protocol == Protocol::Gemini {
                let contents = body["contents"]
                    .as_array_mut()
                    .expect("Gemini contents are an array");
                if !stream.text.is_empty() {
                    contents.push(json!({"role": "model", "parts": [{"text": stream.text}]}));
                }
                contents.push(json!({"role": "user", "parts": [{"text": completion}]}));
            } else {
                let messages = body["messages"]
                    .as_array_mut()
                    .expect("messages are an array");
                if !stream.text.is_empty() {
                    let mut message = json!({"role": "assistant", "content": stream.text});
                    if protocol == Protocol::DeepSeek
                        || matches!(protocol, Protocol::Kimi | Protocol::HuggingFace)
                            && !stream.reasoning.is_empty()
                    {
                        message["reasoning_content"] = json!(stream.reasoning);
                    }
                    if protocol == Protocol::OpenRouter && !stream.reasoning_details.is_empty() {
                        message["reasoning_details"] = json!(stream.reasoning_details);
                    }
                    messages.push(message);
                }
                messages.push(json!({"role": "user", "content": completion}));
            }
            if !stream.text.is_empty() {
                on_text("\n\n")?;
            }
            continue;
        }
        if responses {
            let input = body["input"]
                .as_array_mut()
                .expect("Responses input is an array");
            input.extend(stream.response_items);
            input.extend(results);
            input.extend(
                images
                    .iter()
                    .map(|image| tool_image(protocol, responses, image)),
            );
        } else if protocol == Protocol::Gemini {
            let contents = body["contents"]
                .as_array_mut()
                .expect("Gemini contents are an array");
            contents.push(json!({"role": "model", "parts": stream.response_items}));
            results.extend(
                images
                    .iter()
                    .map(|image| tool_image(protocol, responses, image)),
            );
            contents.push(json!({"role": "user", "parts": results}));
        } else {
            let messages = body["messages"]
                .as_array_mut()
                .expect("messages are an array");
            if protocol.uses_anthropic() {
                messages.push(json!({"role": "assistant", "content": stream.response_items}));
                messages.push(json!({"role": "user", "content": results}));
            } else {
                let mut message = json!({"role": "assistant", "content": stream.text, "tool_calls": stream.response_items});
                if protocol == Protocol::DeepSeek
                    || (matches!(protocol, Protocol::Kimi | Protocol::HuggingFace)
                        && !stream.reasoning.is_empty())
                {
                    message["reasoning_content"] = json!(stream.reasoning);
                }
                if protocol == Protocol::OpenRouter && !stream.reasoning_details.is_empty() {
                    message["reasoning_details"] = json!(stream.reasoning_details);
                }
                messages.push(message);
                messages.extend(results);
            }
            messages.extend(
                images
                    .iter()
                    .map(|image| tool_image(protocol, responses, image)),
            );
        }
    }
    Err(io::Error::other("tool round limit reached"))
}

fn decode_tool_arguments(raw: Option<&Value>, schema: &Value) -> Result<Value, String> {
    let required = schema["required"].as_array().map_or(&[][..], Vec::as_slice);
    let value = match raw {
        Some(Value::String(raw)) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|_| "Invalid tool arguments; send a JSON object".to_owned())?,
        Some(Value::Null) | None if required.is_empty() => json!({}),
        Some(Value::String(raw)) if raw.trim().is_empty() && required.is_empty() => json!({}),
        Some(value) => value.clone(),
        None => json!({}),
    };
    let fields = value
        .as_object()
        .ok_or_else(|| "Invalid tool arguments; send a JSON object".to_owned())?;
    let missing: Vec<_> = required
        .iter()
        .filter_map(Value::as_str)
        .filter(|key| !fields.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Missing required tool arguments: {}",
            missing.join(", ")
        ));
    }
    Ok(value)
}

fn tool_image(protocol: Protocol, responses: bool, image: &Value) -> Value {
    let mime = image["mime_type"].as_str().unwrap_or_default();
    let data = image["data"].as_str().unwrap_or_default();
    let url = format!("data:{mime};base64,{data}");
    if responses {
        json!({"type": "message", "role": "user", "content": [{"type": "input_image", "image_url": url}]})
    } else if protocol.uses_anthropic() {
        json!({"role": "user", "content": [{"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}}]})
    } else if protocol == Protocol::Gemini {
        json!({"inlineData": {"mimeType": mime, "data": data}})
    } else if protocol.uses_ollama() {
        json!({"role": "user", "content": "Image loaded by read_image.", "images": [data]})
    } else {
        json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": url}}]})
    }
}

fn copilot_capi(config: Option<&crate::config::Config>, model: &str, fast: bool) -> Value {
    let capi = config.map(|config| &config.setting("providers")["copilot"]["capi"]);
    let mut options = serde_json::Map::new();
    if let Some(enabled) = capi.and_then(|value| value["enable_web_socket_responses"].as_bool()) {
        options.insert("enableWebSocketResponses".into(), json!(enabled));
    }
    if fast {
        options.insert("autoTier".into(), json!("fast"));
    } else {
        if model == "auto"
            && let Some(tier) = capi
                .and_then(|value| value["auto_tier"].as_str())
                .filter(|tier| matches!(*tier, "efficiency" | "balance" | "intelligence"))
        {
            options.insert("autoTier".into(), json!(tier));
        }
        if matches!(model, "auto" | "fusion")
            && let Some(tier) = capi
                .and_then(|value| value["fusion_tier"].as_str())
                .filter(|tier| matches!(*tier, "standard" | "high" | "max"))
        {
            options.insert("fusionTier".into(), json!(tier));
        }
    }
    json!(options)
}

fn finish_transfer<T>(
    mut child: std::process::Child,
    cancellation: Option<&Cancellation>,
    read: impl FnOnce() -> io::Result<T>,
) -> io::Result<(io::Result<T>, std::process::ExitStatus)> {
    if let Some(cancellation) = cancellation {
        return cancellation.run(child, read);
    }
    let result = read();
    if result.is_err() {
        let _ = child.kill();
    }
    Ok((result, child.wait()?))
}

fn chat_messages(messages: &[TranscriptMessage]) -> Vec<TranscriptMessage> {
    let (latest, history) = messages
        .split_last()
        .expect("the current prompt is present");
    let mut chat = Vec::<TranscriptMessage>::new();
    let mut pending = None;
    let mut summaries = Vec::new();
    let mut shell = Vec::new();
    let attach_shell = |mut user: TranscriptMessage, shell: &mut Vec<&str>| {
        if !shell.is_empty() {
            user.content = format!("{}\n\n{}", shell.join("\n\n"), user.content);
            shell.clear();
        }
        user
    };

    // Skip unanswered prompts while preserving user-run commands as context.
    for message in history {
        if message.role == "system" {
            summaries.push(message.content.as_str());
        } else if message.role == "user" {
            if crate::user_shell::saved_command(&message.content).is_some() {
                shell.push(message.content.as_str());
            } else {
                pending = Some(message.to_owned());
            }
        } else if let Some(user) = pending.take() {
            chat.push(attach_shell(user, &mut shell));
            chat.push(message.to_owned());
        } else if let Some(previous) = chat.last_mut() {
            previous.content.push_str("\n\n");
            previous.content.push_str(&message.content);
        }
    }
    if !summaries.is_empty() {
        chat.splice(
            0..0,
            [
                TranscriptMessage {
                    role: "user",
                    content: format!("Earlier conversation summary:\n{}", summaries.join("\n\n")),
                },
                TranscriptMessage {
                    role: "assistant",
                    content: "I’ll use the summary as background for your next request.".to_owned(),
                },
            ],
        );
    }
    if !chat.is_empty() {
        chat.insert(
            0,
            TranscriptMessage {
                role: "system",
                content: "Answer the latest request using relevant history.".to_owned(),
            },
        );
    }
    chat.push(attach_shell(latest.to_owned(), &mut shell));
    chat
}

fn merge_reasoning_detail(details: &mut Vec<Value>, fragment: &Value) {
    let Some(fields) = fragment.as_object() else {
        return;
    };
    let slot = details.iter_mut().find(|detail| {
        detail["type"] == fragment["type"]
            && if let Some(index) = fragment["index"].as_u64() {
                detail["index"] == index
            } else {
                fragment["id"].as_str().is_some() && detail["id"] == fragment["id"]
            }
    });
    let Some(slot) = slot.and_then(Value::as_object_mut) else {
        details.push(fragment.clone());
        return;
    };
    for (field, part) in fields {
        if let Some(Value::String(existing)) = slot.get_mut(field)
            && matches!(field.as_str(), "text" | "summary" | "data" | "signature")
            && let Some(part) = part.as_str()
        {
            existing.push_str(part);
        } else if !part.is_null() || !slot.contains_key(field) {
            slot.insert(field.clone(), part.clone());
        }
    }
}

struct StreamEnd {
    text: String,
    reasoning: String,
    reasoning_details: Vec<Value>,
    response_items: Vec<Value>,
    status: Option<u16>,
    provider_error: Option<String>,
    done: bool,
    usage: Usage,
}

const RATE_LIMIT_KINDS: [(&str, &str); 5] = [
    ("requests", "Requests"),
    ("tokens", "Tokens"),
    ("input-tokens", "Input tokens"),
    ("output-tokens", "Output tokens"),
    ("project-tokens", "Project tokens"),
];

fn rate_header_pairs(kind: &str) -> [(String, String); 2] {
    [
        (
            format!("x-ratelimit-remaining-{kind}"),
            format!("x-ratelimit-limit-{kind}"),
        ),
        (
            format!("anthropic-ratelimit-{kind}-remaining"),
            format!("anthropic-ratelimit-{kind}-limit"),
        ),
    ]
}

fn rate_limit_rows(headers: &std::collections::HashMap<String, u64>) -> Vec<String> {
    let group = |value: u64| {
        value
            .to_string()
            .as_bytes()
            .rchunks(3)
            .rev()
            .map(|part| std::str::from_utf8(part).expect("decimal digits"))
            .collect::<Vec<_>>()
            .join(",")
    };
    RATE_LIMIT_KINDS
        .iter()
        .filter_map(|&(kind, label)| {
            rate_header_pairs(kind)
                .into_iter()
                .find_map(|(remaining, limit)| {
                    let remaining = group(*headers.get(&remaining)?);
                    let total = headers
                        .get(&limit)
                        .map_or_else(String::new, |&value| format!(" / {}", group(value)));
                    Some(format!("{label} · {remaining}{total} left"))
                })
        })
        .collect()
}

fn responses_text(
    seen: &mut std::collections::HashMap<(u64, u64), String>,
    index: u64,
    content_index: u64,
    text: &str,
    delta: bool,
    on_text: &mut impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let previous = seen.entry((index, content_index)).or_default();
    if delta {
        on_text(text)?;
        previous.push_str(text);
    } else if let Some(tail) = text.strip_prefix(previous.as_str()) {
        if !tail.is_empty() {
            on_text(tail)?;
        }
        *previous = text.to_owned();
    }
    Ok(())
}

fn responses_item_text(
    seen: &mut std::collections::HashMap<(u64, u64), String>,
    index: u64,
    item: &Value,
    on_text: &mut impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    if item["type"] == "message" {
        for (part, value) in item["content"].as_array().into_iter().flatten().enumerate() {
            if matches!(value["type"].as_str(), Some("output_text" | "refusal"))
                && let Some(text) = value["text"].as_str().or_else(|| value["refusal"].as_str())
            {
                responses_text(seen, index, part as u64, text, false, on_text)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn read_provider_stream(
    reader: impl BufRead,
    protocol: Protocol,
    on_text: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<StreamEnd> {
    let responses = matches!(protocol, Protocol::Xai | Protocol::ChatGptPlan);
    read_provider_stream_with_shape(reader, protocol, responses, on_text)
}

fn read_provider_stream_with_shape(
    mut reader: impl BufRead,
    protocol: Protocol,
    responses: bool,
    mut on_text: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<StreamEnd> {
    let mut done = false;
    let mut usage = Usage::default();
    let mut anthropic_input = [0u64; 3];
    let mut status = None;
    let mut provider_error = None;
    let mut event_name = String::new();
    let mut response_items = Vec::new();
    let mut text_output = String::new();
    let mut reasoning = String::new();
    let mut reasoning_details = Vec::new();
    let mut indexed = std::collections::BTreeMap::<u64, Value>::new();
    let mut partial_inputs = std::collections::HashMap::<u64, String>::new();
    let mut seen_parts = std::collections::HashMap::new();
    let mut headers = std::collections::HashMap::new();
    let mut buffer = String::new();
    loop {
        buffer.clear();
        if reader.read_line(&mut buffer)? == 0 {
            break;
        }
        let line = buffer.trim();
        if line.is_empty() {
            event_name.clear();
            continue;
        }
        if let Some(event) = line.strip_prefix("event:") {
            event_name = event.trim().to_owned();
            continue;
        }
        if let Some((name, value)) = line
            .strip_prefix("RATE_HEADER ")
            .and_then(|line| line.split_once('='))
        {
            if (1..=18).contains(&value.len())
                && value.bytes().all(|byte| byte.is_ascii_digit())
                && let Ok(value) = value.parse::<u64>()
            {
                headers.insert(name.to_owned(), value);
            }
            continue;
        }
        if let Some(code) = line.strip_prefix("HTTP_STATUS=") {
            let code = code.parse::<u16>().map_err(io::Error::other)?;
            status = Some(code);
            continue;
        }
        let line = if !protocol.uses_ollama() {
            if let Some(data) = line.strip_prefix("data:") {
                let data = data.trim();
                if data == "[DONE]" {
                    done |= !protocol.uses_anthropic()
                        && !matches!(
                            protocol,
                            Protocol::DeepSeek
                                | Protocol::Gemini
                                | Protocol::Xai
                                | Protocol::ChatGptPlan
                        );
                    continue;
                }
                data
            } else if line.starts_with('{') {
                line
            } else {
                continue;
            }
        } else {
            line
        };
        let value: Value = serde_json::from_str(line).map_err(|error| {
            io::Error::other(format!("invalid {} stream: {error}", protocol.label()))
        })?;
        if let Some(error) = value["error"]
            .as_str()
            .or_else(|| value["error"]["message"].as_str())
        {
            provider_error = Some(error.escape_debug().to_string());
        }
        if responses {
            let kind = value["type"].as_str().unwrap_or(&event_name);
            let response = &value["response"];
            let index = value["output_index"].as_u64().unwrap_or(0);
            let part = value["content_index"].as_u64().unwrap_or(0);
            match kind {
                "response.output_text.delta" | "response.refusal.delta" => {
                    if let Some(text) = value["delta"].as_str().filter(|text| !text.is_empty()) {
                        if protocol != Protocol::Xai {
                            responses_text(&mut seen_parts, index, part, text, true, &mut on_text)?;
                        } else {
                            on_text(text)?;
                        }
                    }
                }
                "response.output_text.done" | "response.refusal.done"
                    if protocol != Protocol::Xai =>
                {
                    if let Some(text) = value["text"].as_str().or_else(|| value["refusal"].as_str())
                    {
                        responses_text(&mut seen_parts, index, part, text, false, &mut on_text)?;
                    }
                }
                "response.output_item.done" => {
                    if protocol != Protocol::Xai {
                        responses_item_text(&mut seen_parts, index, &value["item"], &mut on_text)?;
                    }
                    if value["item"].is_object() {
                        response_items.push(value["item"].clone());
                    }
                }
                "response.completed" | "response.incomplete" => {
                    let reason = response["incomplete_details"]["reason"].as_str();
                    usage.truncated |= reason == Some("max_output_tokens");
                    if response["status"] == "completed"
                        || protocol != Protocol::ChatGptPlan
                            && kind == "response.incomplete"
                            && reason == Some("max_output_tokens")
                    {
                        if let Some(items) = response["output"]
                            .as_array()
                            .filter(|items| !items.is_empty())
                        {
                            response_items = items.clone();
                        }
                        if protocol != Protocol::Xai {
                            for (index, item) in response["output"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .enumerate()
                            {
                                responses_item_text(
                                    &mut seen_parts,
                                    index as u64,
                                    item,
                                    &mut on_text,
                                )?;
                            }
                        }
                        done = true;
                        let stats = &response["usage"];
                        usage.input_tokens = stats["input_tokens"].as_u64().unwrap_or(0);
                        usage.output_tokens = stats["output_tokens"].as_u64().unwrap_or(0);
                        usage.cached_input_tokens = stats["input_tokens_details"]["cached_tokens"]
                            .as_u64()
                            .unwrap_or(0);
                    } else {
                        provider_error = Some(
                            reason
                                .unwrap_or("response did not complete")
                                .escape_debug()
                                .to_string(),
                        );
                    }
                }
                "error" | "response.failed" => {
                    let error = response["error"]["message"]
                        .as_str()
                        .or_else(|| value["error"]["message"].as_str())
                        .or_else(|| value["message"].as_str())
                        .unwrap_or("response did not complete");
                    provider_error = Some(error.escape_debug().to_string());
                }
                _ => {}
            }
            continue;
        }
        if protocol == Protocol::Gemini {
            if let Some(candidates) = value["candidates"].as_array() {
                for candidate in candidates {
                    if let Some(parts) = candidate["content"]["parts"].as_array() {
                        for part in parts {
                            // Coalesce plain text only. Function calls and signed or typed parts
                            // must retain their exact shape when echoed in the next tool round.
                            let plain_text = |part: &Value| {
                                part.as_object().is_some_and(|fields| fields.len() == 1)
                                    && part["text"].is_string()
                            };
                            if plain_text(part)
                                && let Some(previous) =
                                    response_items.last_mut().filter(|value| plain_text(value))
                                && let Value::String(text) = &mut previous["text"]
                            {
                                text.push_str(part["text"].as_str().unwrap_or_default());
                            } else {
                                response_items.push(part.clone());
                            }
                            if part["thought"] != true
                                && let Some(text) =
                                    part["text"].as_str().filter(|text| !text.is_empty())
                            {
                                on_text(text)?;
                            }
                        }
                    }
                    usage.truncated |= candidate["finishReason"] == "MAX_TOKENS";
                    done |= candidate["finishReason"]
                        .as_str()
                        .is_some_and(|reason| !reason.is_empty());
                }
            }
            let stats = &value["usageMetadata"];
            if let Some(count) = stats["promptTokenCount"].as_u64() {
                usage.input_tokens = count;
            }
            if let Some(count) = stats["candidatesTokenCount"].as_u64() {
                usage.output_tokens = count;
            }
            if let Some(count) = stats["cachedContentTokenCount"].as_u64() {
                usage.cached_input_tokens = count;
            }
            continue;
        }
        if protocol.uses_ollama() {
            if let Some(calls) = value["message"]["tool_calls"].as_array() {
                response_items.extend(calls.iter().cloned());
            }
        } else if protocol.uses_anthropic() {
            let index = value["index"].as_u64().unwrap_or(0);
            let delta = &value["delta"];
            match value["type"].as_str() {
                Some("content_block_start") if value["content_block"].is_object() => {
                    indexed.insert(index, value["content_block"].clone());
                }
                Some("content_block_delta") => match delta["type"].as_str() {
                    Some("input_json_delta") => partial_inputs
                        .entry(index)
                        .or_default()
                        .push_str(delta["partial_json"].as_str().unwrap_or_default()),
                    Some("text_delta") | Some("thinking_delta") | Some("signature_delta") => {
                        let field = match delta["type"].as_str() {
                            Some("thinking_delta") => "thinking",
                            Some("signature_delta") => "signature",
                            _ => "text",
                        };
                        if let Some(block) = indexed.get_mut(&index)
                            && let Some(fragment) = delta[field].as_str()
                        {
                            if let Value::String(value) = &mut block[field] {
                                value.push_str(fragment);
                            } else {
                                block[field] = json!(fragment);
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        } else {
            let delta = &value["choices"][0]["delta"];
            reasoning.push_str(delta["reasoning_content"].as_str().unwrap_or_default());
            if protocol == Protocol::OpenRouter {
                for detail in delta["reasoning_details"].as_array().into_iter().flatten() {
                    merge_reasoning_detail(&mut reasoning_details, detail);
                }
            }
            for call in delta["tool_calls"].as_array().into_iter().flatten() {
                let index = call["index"].as_u64().unwrap_or(0);
                let current = indexed.entry(index).or_insert_with(|| {
                    json!({
                        "type": "function", "function": {"name": "", "arguments": ""},
                    })
                });
                if call["id"].is_string() {
                    current["id"] = call["id"].clone();
                }
                for field in ["name", "arguments"] {
                    if let Some(fragment) = call["function"][field].as_str()
                        && let Value::String(value) = &mut current["function"][field]
                    {
                        value.push_str(fragment);
                    }
                }
            }
        }
        let content = match protocol {
            provider if provider.uses_ollama() => &value["message"]["content"],
            provider if provider.uses_anthropic() => match value["type"].as_str() {
                Some("content_block_start") if value["content_block"]["type"] == "text" => {
                    &value["content_block"]["text"]
                }
                Some("content_block_delta") if value["delta"]["type"] == "text_delta" => {
                    &value["delta"]["text"]
                }
                _ => &Value::Null,
            },
            _ => &value["choices"][0]["delta"]["content"],
        };
        if let Some(text) = content.as_str()
            && !text.is_empty()
        {
            text_output.push_str(text);
            on_text(text)?;
        }
        usage.truncated |= [
            &value["done_reason"],
            &value["delta"]["stop_reason"],
            &value["choices"][0]["finish_reason"],
        ]
        .into_iter()
        .any(|reason| {
            matches!(
                reason.as_str(),
                Some("length" | "max_tokens" | "max_output_tokens")
            )
        });
        if protocol.uses_anthropic() {
            let stats = if value["type"] == "message_start" {
                &value["message"]["usage"]
            } else {
                &value["usage"]
            };
            for (total, field) in anthropic_input.iter_mut().zip([
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]) {
                if let Some(count) = stats[field].as_u64() {
                    *total = count;
                }
            }
            usage.input_tokens = anthropic_input.into_iter().fold(0, u64::saturating_add);
            usage.cached_input_tokens = anthropic_input[1];
            if let Some(count) = stats["output_tokens"].as_u64() {
                usage.output_tokens = count;
            }
            done |= value["type"] == "message_stop";
        } else if !protocol.uses_ollama() {
            if let Some(count) = value["usage"]["prompt_tokens"].as_u64() {
                usage.input_tokens = count;
            }
            let stats = &value["usage"];
            let cached = match protocol {
                Protocol::DeepSeek => stats["prompt_cache_hit_tokens"].as_u64(),
                Protocol::Kimi => stats["cached_tokens"].as_u64(),
                _ => None,
            };
            if let Some(count) =
                cached.or_else(|| stats["prompt_tokens_details"]["cached_tokens"].as_u64())
            {
                usage.cached_input_tokens = count;
            }
            if let Some(count) = value["usage"]["completion_tokens"].as_u64() {
                usage.output_tokens = count;
            }
            done |= value["choices"][0]["finish_reason"].as_str().is_some();
        } else if value["done"].as_bool() == Some(true) {
            done = true;
            usage.input_tokens = value["prompt_eval_count"].as_u64().unwrap_or(0);
            usage.output_tokens = value["eval_count"].as_u64().unwrap_or(0);
        }
    }
    if status.is_some_and(|code| (200..300).contains(&code)) {
        usage.rate_limits = rate_limit_rows(&headers);
    }
    for (index, mut item) in indexed {
        if let Some(raw) = partial_inputs.remove(&index) {
            item["input"] = serde_json::from_str(&raw).unwrap_or(Value::Null);
        }
        response_items.push(item);
    }
    Ok(StreamEnd {
        text: text_output,
        reasoning,
        reasoning_details,
        response_items,
        status,
        provider_error,
        done,
        usage,
    })
}

impl StreamEnd {
    fn check_for(&self, protocol: Protocol, url: &str) -> io::Result<()> {
        let label = protocol.label();
        if protocol.uses_ollama()
            && let Some(status @ 400..=599) = self.status
            && !matches!(status, 401 | 403 | 404 | 429)
        {
            let authority = url
                .split_once("://")
                .map_or(url, |(_, tail)| tail)
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            let host = authority
                .rsplit('@')
                .next()
                .filter(|host| !host.is_empty())
                .unwrap_or(label)
                .escape_debug();
            let summary = if status >= 500 {
                format!("{host} failed while answering (error {status})")
            } else {
                format!("{host} rejected the request ({status})")
            };
            let detail = self
                .provider_error
                .as_deref()
                .filter(|detail| !detail.is_empty());
            return Err(io::Error::other(match detail {
                Some(detail) => format!("{summary}: {detail}"),
                None if status >= 500 => format!("{summary}; try again."),
                None => summary,
            }));
        }
        match (self.status, self.provider_error.as_deref(), self.done) {
            (Some(200..=299), None, true) => Ok(()),
            (Some(0) | None, _, _) => Err(io::Error::other(format!(
                "{label} connection ended before completion"
            ))),
            (Some(200..=299), Some(error), _) => Err(io::Error::other(format!("{label}: {error}"))),
            (Some(200..=299), None, false) => Err(io::Error::other(format!(
                "{label} stream ended before completion"
            ))),
            (Some(status), Some(error), _) => {
                Err(io::Error::other(format!("{label} HTTP {status}: {error}")))
            }
            (Some(status), None, _) => Err(io::Error::other(format!("{label} HTTP {status}"))),
        }
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> io::Result<T> {
    serde_json::from_value(value)
        .map_err(|error| io::Error::other(format!("unexpected Ollama response: {error}")))
}

fn provider_curl(protocol: Protocol, url: &str, timeout: Option<Duration>) -> Command {
    let mut command = curl_with_routing(url, timeout, protocol == Protocol::ChatGptPlan);
    if protocol == Protocol::OpenRouter && official_endpoint(Some(url), "openrouter.ai") {
        command.args([
            "--header",
            "X-OpenRouter-Title: Eirene",
            "--header",
            "X-OpenRouter-Categories: cli-agent",
        ]);
    }
    if protocol == Protocol::OmniRoute {
        let authority = url
            .split_once("://")
            .map_or("", |(_, rest)| rest.split('/').next().unwrap_or_default());
        let host = authority
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']').map(|(host, _)| host))
            .unwrap_or_else(|| authority.split(':').next().unwrap_or_default());
        if host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "::1") {
            command.args(["--noproxy", "*"]);
        }
    }
    command
}

fn curl(url: &str, timeout: Option<Duration>) -> Command {
    curl_with_routing(url, timeout, false)
}

fn curl_with_routing(url: &str, timeout: Option<Duration>, use_proxy_environment: bool) -> Command {
    // ChatGPT uses the terminal's proxy environment for its fixed OpenAI endpoints.
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    command
        .args([
            "--disable",
            "--silent",
            "--show-error",
            "--globoff",
            "--compressed",
            "--proto",
            "=http,https",
            "--connect-timeout",
            if use_proxy_environment { "10" } else { "5" },
            "--max-filesize",
            "8388608",
            "--write-out",
            "\nHTTP_STATUS=%{http_code}",
            "--url",
            url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !use_proxy_environment {
        command.args(["--noproxy", "*"]);
    }
    if let Some(seconds) = timeout {
        command.args(["--max-time", &seconds.as_secs_f64().to_string()]);
    }
    command.stdin(Stdio::null());
    command
}

fn parse_response(output: &[u8]) -> io::Result<Value> {
    parse_response_for(output, Protocol::Ollama.label())
}

fn parse_response_for(output: &[u8], label: &str) -> io::Result<Value> {
    let delimiter = output
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or_else(|| io::Error::other("curl did not report an HTTP status"))?;
    let body = &output[..delimiter];
    let status = output[delimiter + 1..]
        .strip_prefix(b"HTTP_STATUS=")
        .ok_or_else(|| io::Error::other("curl did not report an HTTP status"))?;
    let value: Result<Value, _> = serde_json::from_slice(body);
    if !matches!(status, [b'2', b'0'..=b'9', b'0'..=b'9']) {
        let status = String::from_utf8_lossy(status);
        if let Ok(value) = &value
            && let Some(detail) = value["error"]
                .as_str()
                .or_else(|| value["error"]["message"].as_str())
        {
            return Err(io::Error::other(format!(
                "{label} HTTP {status}: {}",
                detail.escape_debug()
            )));
        }
        return Err(io::Error::other(format!("{label} HTTP {status}")));
    }
    value.map_err(|error| io::Error::other(format!("invalid JSON from {label}: {error}")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn chatgpt_honors_proxy_environment_while_local_ollama_bypasses_it() {
        let chatgpt = super::provider_curl(
            super::Protocol::ChatGptPlan,
            "https://api.openai.com/v1/models",
            None,
        );
        let ollama = super::provider_curl(
            super::Protocol::Ollama,
            "http://localhost:11434/api/tags",
            None,
        );
        assert!(!chatgpt.get_args().any(|arg| arg == "--noproxy"));
        assert!(ollama.get_args().any(|arg| arg == "--noproxy"));
    }

    use super::{TranscriptMessage, chat_messages, parse_response, read_provider_stream};

    #[cfg(unix)]
    #[test]
    fn account_endpoint_uses_only_recognized_https_origins() {
        use super::{AccountEndpoint, Protocol};

        let endpoint = AccountEndpoint::from_connection(
            Protocol::CustomAnthropic,
            Some("https://OpenRouter.AI:443/api/v1"),
        )
        .unwrap();
        assert_eq!(endpoint.url, "https://openrouter.ai/api/v1/key");
        let endpoint = AccountEndpoint::from_connection(Protocol::Kimi, None).unwrap();
        assert_eq!(endpoint.url, "https://api.moonshot.ai/v1/users/me/balance");

        for invalid in [
            "http://openrouter.ai/api/v1",
            "https://openrouter.ai.example.invalid/api/v1",
            "https://openrouter.ai:444/api/v1",
            "https://openrouter.ai@other.invalid/api/v1",
            "https://name@openrouter.ai/api/v1",
            "https://openrouter.ai./api/v1",
        ] {
            assert!(
                AccountEndpoint::from_connection(Protocol::CustomOpenAi, Some(invalid)).is_none(),
                "{invalid}"
            );
        }
    }

    fn message(role: &'static str, content: &str) -> TranscriptMessage {
        TranscriptMessage {
            role,
            content: content.to_owned(),
        }
    }

    #[test]
    fn reuses_metadata_for_the_same_model_endpoint_and_credential() {
        let cache = std::sync::Mutex::new(Vec::new());
        let load = |endpoint, model, key, value| {
            super::cached_metadata(&cache, endpoint, model, key, || Ok(value)).unwrap()
        };
        assert_eq!(load("one", "model", Some("token"), 32), 32);
        assert_eq!(load("one", "model", Some("token"), 64), 32);
        assert_eq!(load("two", "model", Some("token"), 64), 64);
        assert_eq!(load("one", "other", Some("token"), 128), 128);
        assert_eq!(load("one", "model", Some("other"), 256), 256);
    }

    #[test]
    fn reads_provider_specific_cached_token_counts() {
        for (protocol, field) in [
            (super::Protocol::DeepSeek, "prompt_cache_hit_tokens"),
            (super::Protocol::Kimi, "cached_tokens"),
        ] {
            let input = format!(
                r#"data: {{"choices":[{{"finish_reason":"stop"}}],"usage":{{"prompt_tokens":100,"{field}":80}}}}
HTTP_STATUS=200"#
            );
            let stream = read_provider_stream(input.as_bytes(), protocol, |_| Ok(())).unwrap();
            assert_eq!(stream.usage.input_tokens, 100);
            assert_eq!(stream.usage.cached_input_tokens, 80);
        }
    }

    #[test]
    fn coalesces_gemini_text_without_combining_signed_parts() {
        let input = br#"data: {"candidates":[{"content":{"parts":[{"text":"first"},{"text":" second"}]}}]}
data: {"candidates":[{"content":{"parts":[{"text":"signed","thoughtSignature":"fixture"},{"text":" third"},{"text":" fourth"}]},"finishReason":"STOP"}]}
HTTP_STATUS=200"#;
        let mut visible = String::new();
        let reply = read_provider_stream(&input[..], super::Protocol::Gemini, |chunk| {
            visible.push_str(chunk);
            Ok(())
        })
        .unwrap();
        assert_eq!(visible, "first secondsigned third fourth");
        assert_eq!(
            reply.response_items,
            vec![
                super::json!({"text":"first second"}),
                super::json!({"text":"signed", "thoughtSignature":"fixture"}),
                super::json!({"text":" third fourth"}),
            ]
        );
    }

    #[test]
    fn reads_anthropic_events_without_exposing_thinking() {
        let input = br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":10,"cache_creation_input_tokens":2,"output_tokens":1}}}

event: content_block_delta
data: {"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hidden"}}

event: content_block_delta
data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"hello"}}

event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":5,"output_tokens":4}}

event: message_stop
data: {"type":"message_stop"}

HTTP_STATUS=200"#;
        let protocol = super::Protocol::Anthropic;
        let mut text = String::new();
        let stream = read_provider_stream(&input[..], protocol, |piece| {
            text.push_str(piece);
            Ok(())
        })
        .unwrap();
        stream.check_for(protocol, "http://localhost").unwrap();
        assert_eq!(text, "hello");
        assert_eq!(stream.usage.input_tokens, 17);
        assert_eq!(stream.usage.cached_input_tokens, 10);
        assert_eq!(stream.usage.output_tokens, 4);
    }

    #[test]
    fn reads_openai_sse_with_final_usage() {
        let input = br#"data: {"choices":[{"delta":{"content":"hello"}}]}

data: {"choices":[],"usage":{"prompt_tokens":21,"completion_tokens":4}}

data: [DONE]
HTTP_STATUS=200"#;
        let mut answer = String::new();
        let protocol = super::Protocol::OpenAi;
        let stream = read_provider_stream(&input[..], protocol, |piece| {
            answer.push_str(piece);
            Ok(())
        })
        .unwrap();
        stream.check_for(protocol, "http://localhost").unwrap();
        assert_eq!(answer, "hello");
        assert_eq!(stream.usage.input_tokens, 21);
        assert_eq!(stream.usage.output_tokens, 4);
    }

    #[test]
    fn uses_the_smallest_positive_advertised_context() {
        let response = serde_json::json!({"model_info": {
            "encoder.context_length": 32768,
            "decoder.context_length": 8192,
            "invalid.context_length": 0,
            "unrelated": 1024,
        }});
        assert_eq!(super::context_limit(&response), Some(8192));
        assert_eq!(super::context_limit(&serde_json::json!({})), None);
    }

    #[test]
    fn leaves_unanswered_legacy_requests_out_of_chat_history() {
        let messages = [
            message("user", "older interrupted request"),
            message("user", "older tool-only request"),
            message("user", "hello"),
        ];
        let chat = chat_messages(&messages);
        assert_eq!(chat.len(), 1);
        assert_eq!(chat[0].content, "hello");
    }

    #[test]
    fn keeps_user_shell_results_across_unanswered_requests() {
        let result = crate::user_shell::Result {
            output: "a result".into(),
            status: "0".into(),
            seconds: 0.0,
        }
        .record("printf result");
        let messages = [
            message("user", "original question"),
            message("assistant", "original answer"),
            message("user", &result),
            message("user", "interrupted request"),
            message("user", "follow-up"),
        ];
        let chat = chat_messages(&messages);
        assert_eq!(chat.len(), 4);
        assert_eq!(chat[3].content, format!("{result}\n\nfollow-up"));
    }

    #[test]
    fn keeps_completed_turns_and_ends_with_the_current_prompt() {
        let messages = [
            message("user", "original question"),
            message("assistant", "original answer"),
            message("user", "interrupted request"),
            message("user", "follow-up"),
        ];
        let chat = chat_messages(&messages);
        assert_eq!(
            chat.iter().map(|message| message.role).collect::<Vec<_>>(),
            ["system", "user", "assistant", "user"]
        );
        assert_eq!(chat[1].content, "original question");
        assert_eq!(chat[3].content, "follow-up");
    }

    #[test]
    fn streams_visible_text_and_checks_completion() {
        let records = br#"{"message":{"thinking":"hidden","content":""},"done":false}
{"message":{"content":"hello "},"done":false}
{"message":{"content":"world"},"done":true}
HTTP_STATUS=200"#;
        let mut chunks = Vec::new();
        read_provider_stream(&records[..], super::Protocol::Ollama, |text| {
            chunks.push(text.to_owned());
            Ok(())
        })
        .unwrap()
        .check_for(super::Protocol::Ollama, "http://localhost")
        .unwrap();
        assert_eq!(chunks, ["hello ", "world"]);
        assert!(
            read_provider_stream(
                &b"{\"done\":false}\nHTTP_STATUS=200"[..],
                super::Protocol::Ollama,
                |_| Ok(())
            )
            .unwrap()
            .check_for(super::Protocol::Ollama, "http://localhost")
            .is_err()
        );
    }

    #[test]
    fn normalizes_provider_tool_arguments_and_reports_missing_fields() {
        use serde_json::json;
        let read = json!({"type":"object","required":["path"]});
        let object = json!({"path":"README.md"});
        let string = json!(object.to_string());
        assert_eq!(
            super::decode_tool_arguments(Some(&string), &read).unwrap(),
            object
        );
        assert_eq!(
            super::decode_tool_arguments(Some(&object), &read).unwrap(),
            object
        );
        assert_eq!(
            super::decode_tool_arguments(None, &read).unwrap_err(),
            "Missing required tool arguments: path"
        );
        assert_eq!(
            super::decode_tool_arguments(None, &json!({})).unwrap(),
            json!({})
        );
        assert!(super::decode_tool_arguments(Some(&json!("[1]")), &read).is_err());
    }

    #[test]
    fn assembles_streamed_tool_calls_by_index() {
        let records = br#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"second","function":{"name":"list_dir","arguments":"{}"}},{"index":0,"id":"first","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}
data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"README.md\"}"}}]},"finish_reason":"tool_calls"}]}
HTTP_STATUS=200"#;
        let stream =
            read_provider_stream(&records[..], super::Protocol::OpenAi, |_| Ok(())).unwrap();
        stream
            .check_for(super::Protocol::OpenAi, "http://localhost")
            .unwrap();
        let calls = stream.response_items;
        assert_eq!(calls[0]["id"], "first");
        assert_eq!(calls[0]["function"]["name"], "read_file");
        assert_eq!(calls[0]["function"]["arguments"], r#"{"path":"README.md"}"#);
        assert_eq!(calls[1]["id"], "second");
    }

    #[test]
    fn explains_generic_ollama_rejections_without_url_credentials() {
        let stream = read_provider_stream(
            &b"{\"error\":\"bad prompt\"}\nHTTP_STATUS=400"[..],
            super::Protocol::Ollama,
            |_| Ok(()),
        )
        .unwrap();
        let error = stream
            .check_for(
                super::Protocol::Ollama,
                "http://user:secret@localhost:1234/api/chat",
            )
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "localhost:1234 rejected the request (400): bad prompt"
        );
    }

    #[test]
    fn decodes_response_and_preserves_provider_errors() {
        let value = parse_response(b"{\"models\":[]}\nHTTP_STATUS=200").unwrap();
        assert_eq!(value["models"], serde_json::json!([]));
        let error =
            parse_response(b"{\"error\":\"model not found\"}\nHTTP_STATUS=404").unwrap_err();
        assert_eq!(error.to_string(), "Ollama HTTP 404: model not found");
        assert!(parse_response(b"bad json\nHTTP_STATUS=200").is_err());
    }
}
