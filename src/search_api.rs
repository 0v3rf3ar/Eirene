use crate::cancellation::Cancellation;
use serde_json::Value;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

pub const INLINE_KEY_ERROR: &str =
    "run /search-api without arguments, then enter the key in the hidden prompt";
pub const REMOVE_ERROR: &str = "could not save search API settings; check the config file";
pub const ACTIONS: &[(&str, &str, &str)] = &[
    ("keep", "keep saved key", ""),
    ("replace", "replace key", "enter a new key"),
    ("remove", "remove key", "remove this provider's saved key"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Tavily,
    Exa,
}

impl Provider {
    pub const ALL: [Self; 2] = [Self::Tavily, Self::Exa];

    pub fn id(self) -> &'static str {
        match self {
            Self::Tavily => "tavily",
            Self::Exa => "exa",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tavily => "Tavily API",
            Self::Exa => "Exa API",
        }
    }

    pub fn url(self) -> &'static str {
        match self {
            Self::Tavily => "https://api.tavily.com/search",
            Self::Exa => "https://api.exa.ai/search",
        }
    }

    pub fn env_key(self) -> Option<String> {
        std::env::var(match self {
            Self::Tavily => "TAVILY_API_KEY",
            Self::Exa => "EXA_API_KEY",
        })
        .ok()
        .filter(|key| !key.trim().is_empty())
    }

    pub fn credential(self, action: &str, key: Option<&str>) -> io::Result<Option<String>> {
        crate::credentials::credential(&format!("search:{}", self.id()), action, key)
    }
}

pub fn detail(configured: bool) -> &'static str {
    if configured {
        "configured"
    } else {
        "optional web search"
    }
}

pub fn command_args(text: &str) -> Option<&str> {
    let (command, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    command
        .eq_ignore_ascii_case("/search-api")
        .then(|| args.trim())
}

pub fn headless(
    choices: Vec<String>,
    has_inputs: bool,
    output: &mut String,
    data: &mut Value,
) -> io::Result<()> {
    use crate::config::Config;

    let config = Config::load()?;
    let options = Provider::ALL.map(|p| (p.id(), p.label(), detail(config.search_configured(p))));
    let mut choices = choices.into_iter();
    if let Some(id) = choose("search API", &options, choices.next(), output, data)? {
        let provider = Provider::ALL.into_iter().find(|p| p.id() == id).unwrap();
        let action = if config.search_configured(provider) {
            choose(provider.label(), ACTIONS, choices.next(), output, data)?
        } else {
            Some("replace".into())
        };
        match action.as_deref() {
            Some("remove") => {
                Config::save_search_api(provider, None)
                    .map_err(|_| io::Error::other(REMOVE_ERROR))?;
                output.push_str("search API removed\n");
            }
            Some("replace") => {
                return Err(io::Error::other(
                    "configure credentials beforehand; headless commands do not read secrets",
                ));
            }
            _ => {}
        }
    }
    if choices.next().is_some() || has_inputs {
        return Err(io::Error::other(
            "unused --choice or --command-input arguments",
        ));
    }
    Ok(())
}

fn choose(
    title: &str,
    options: &[(&str, &str, &str)],
    choice: Option<String>,
    output: &mut String,
    data: &mut Value,
) -> io::Result<Option<String>> {
    if let Some(choice) = choice {
        return if options.iter().any(|(key, _, _)| *key == choice) {
            Ok(Some(choice))
        } else {
            Err(io::Error::other(format!(
                "invalid --choice {choice:?} for {title}"
            )))
        };
    }
    *data = Value::Array(options.iter().map(|(key, label, detail)| {
        serde_json::json!({"key": key, "label": label, "details": [detail]})
    }).collect());
    output.push_str(title);
    output.push('\n');
    for (key, label, detail) in options {
        output.push_str(&format!("  {key} — {label}"));
        if !detail.is_empty() {
            output.push_str(&format!(" — {detail}"));
        }
        output.push('\n');
    }
    if options.iter().any(|(key, _, _)| *key == "replace") {
        return Err(io::Error::other(
            "an explicit --choice KEY is required for this action",
        ));
    }
    Ok(None)
}

pub fn validate_key(provider: Provider, raw: &str) -> Result<&str, &'static str> {
    let key = raw.trim();
    if key.is_empty() {
        return Err("API key is empty");
    }
    if raw.chars().count() > 512 {
        return Err("API key is too long; paste only the key from the dashboard");
    }
    if provider == Provider::Exa {
        if key.starts_with("tvly-") || key.len() < 8 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Expected an Exa key containing no spaces");
        }
        return Ok(key);
    }
    if key.strip_prefix("tvly-").is_some_and(|suffix| {
        suffix.len() >= 8
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }) {
        Ok(key)
    } else {
        Err("Expected a Tavily key starting with tvly- and containing no spaces")
    }
}

pub struct CheckError {
    pub message: &'static str,
    pub rejected_key: bool,
}

pub fn check_key(
    provider: Provider,
    key: &str,
    cancellation: &Cancellation,
) -> Result<&'static str, CheckError> {
    const MAX_BODY: usize = 2_000_000;
    const STATUS_BYTES: usize = 4;

    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--silent",
        "--proto",
        "=https",
        "--max-time",
        "20",
        "--compressed",
        "--max-filesize",
        "2000000",
        "--header",
        "@-",
        "--write-out",
        "\n%{http_code}",
    ]);
    match provider {
        Provider::Tavily => command.args(["--url", "https://api.tavily.com/usage"]),
        Provider::Exa => command.args([
            "--header",
            "Content-Type: application/json",
            "--data-binary",
            r#"{"query":"Exa","numResults":1,"type":"lite"}"#,
            "--url",
            provider.url(),
        ]),
    };
    // Keep the key out of the child process arguments and suppress provider diagnostics.
    let error = |message| CheckError {
        message,
        rejected_key: false,
    };
    let connection = || error("Search API connection failed or timed out; try again later");
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| connection())?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut bytes = Vec::new();
    let (read, exit) = cancellation
        .run(child, || {
            writeln!(stdin, "Authorization: Bearer {key}")?;
            drop(stdin);
            stdout
                .take((MAX_BODY + STATUS_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_BODY + STATUS_BYTES {
                return Err(io::Error::other("response too large"));
            }
            Ok(())
        })
        .map_err(|_| connection())?;
    if bytes.len() > MAX_BODY + STATUS_BYTES {
        return Err(error("Search API response exceeded the download limit"));
    }
    read.map_err(|_| connection())?;
    let delimiter = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or_else(connection)?;
    let (body, status) = (&bytes[..delimiter], &bytes[delimiter + 1..]);
    let clipped = exit.code() == Some(63);
    if !exit.success() && !clipped {
        return Err(connection());
    }
    match status {
        b"200" => {}
        b"401" | b"403" => {
            return Err(CheckError {
                message: "Search API key was rejected; update it with /search-api",
                rejected_key: true,
            });
        }
        b"402" | b"432" | b"433" => {
            return Err(error(
                "Search API credit or spending limit reached; check /search-api",
            ));
        }
        b"429" => {
            return Err(error(
                "Search API is rate limited; try again after its cooldown",
            ));
        }
        b"400" | b"422" => {
            return Err(error(
                "Search API rejected the request; use a shorter, focused query",
            ));
        }
        b"000" => return Err(connection()),
        _ => {
            return Err(error(
                "Search API is temporarily unavailable; try again later",
            ));
        }
    }
    if clipped {
        return Err(error("Search API response exceeded the download limit"));
    }
    let data: Value = serde_json::from_slice(body)
        .map_err(|_| error("Search API returned an unreadable response"))?;
    let has_error = match &data["error"] {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        Value::Bool(true) => true,
    };
    if !data.is_object() || has_error {
        return Err(error("Search API returned an unexpected response"));
    }
    if provider == Provider::Exa {
        return data["results"]
            .as_array()
            .map(|_| "key verified")
            .ok_or_else(|| error("Search API returned an unexpected response"));
    }
    let info = data["key"]
        .as_object()
        .ok_or_else(|| error("Search API returned unexpected usage information"))?;
    if info
        .get("usage")
        .and_then(Value::as_f64)
        .zip(info.get("limit").and_then(Value::as_f64))
        .is_some_and(|(used, limit)| used >= limit)
    {
        Ok("key verified; its credit limit is reached")
    } else {
        Ok("key verified")
    }
}
