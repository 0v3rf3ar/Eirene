//! HTTP setup, credential handling, body encoding and response validation.

use super::{Cancellation, Protocol, official_endpoint};
use serde_json::Value;
use std::io;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestEncoding {
    Gzip,
    Zstd,
}

impl RequestEncoding {
    pub(super) fn select(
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

    pub(super) fn header(self) -> &'static str {
        match self {
            Self::Gzip => "Content-Encoding: gzip",
            Self::Zstd => "Content-Encoding: zstd",
        }
    }

    pub(super) fn encode(self, body: &[u8]) -> io::Result<Option<Vec<u8>>> {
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

pub(super) struct RequestBodyFile(pub(super) std::path::PathBuf);

impl RequestBodyFile {
    pub(super) fn create(bytes: &[u8]) -> io::Result<Self> {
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

pub(crate) fn remove_credential_environment(command: &mut Command) {
    for name in [
        "XAI_API_KEY",
        "HF_TOKEN",
        "OPENROUTER_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
    ] {
        command.env_remove(name);
    }
    for protocol in Protocol::SUPPORTED {
        command.env_remove(protocol.key_variable());
    }
}

pub(super) fn authenticated(
    command: &mut Command,
    protocol: Protocol,
    api_key: Option<&str>,
    body: Option<&str>,
) -> io::Result<Option<String>> {
    remove_credential_environment(command);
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

pub(super) fn redact_error(error: io::Error, api_key: Option<&str>) -> io::Error {
    let Some(key) = api_key else { return error };
    let escaped = key.escape_debug().to_string();
    let message = error
        .to_string()
        .replace(&escaped, "[redacted]")
        .replace(key, "[redacted]");
    io::Error::new(error.kind(), message)
}

pub(super) fn append_config_value(output: &mut String, value: &str) {
    let mut offset = 0;
    for (index, _) in value.match_indices(['\\', '"']) {
        output.push_str(&value[offset..index]);
        output.push('\\');
        offset = index;
    }
    output.push_str(&value[offset..]);
}

pub(super) fn check_connection(status: std::process::ExitStatus) -> io::Result<()> {
    if status.code() == Some(7) {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "Could not connect (curl 7). Check the server is running and the base URL has the correct host and port.",
        ));
    }
    Ok(())
}

pub(super) fn buffered(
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
        check_connection(status)?;
        if status.code() == Some(28) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Provider connection timed out (curl 28)",
            ));
        }
        if !status.success() {
            let kind = if retryable_transport(status.code()) {
                io::ErrorKind::ConnectionAborted
            } else {
                io::ErrorKind::Other
            };
            return Err(io::Error::new(
                kind,
                format!("provider request failed ({status})"),
            ));
        }
        return content;
    }
    let output = command.output()?;
    check_connection(output.status)?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "provider request failed: {}",
            detail.trim().escape_debug()
        )));
    }
    Ok(output.stdout)
}

pub(super) fn retryable_transport(code: Option<i32>) -> bool {
    matches!(
        code,
        Some(5 | 6 | 7 | 16 | 18 | 28 | 35 | 52 | 55 | 56 | 92 | 95 | 96)
    )
}

pub(super) fn finish_transfer<T>(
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

pub(super) fn provider_curl(protocol: Protocol, url: &str, timeout: Option<Duration>) -> Command {
    let mut command = curl_with_routing(url, timeout, protocol == Protocol::ChatGptPlan);
    if protocol == Protocol::OpenRouter && official_endpoint(Some(url), "openrouter.ai") {
        command.args([
            "--header",
            "X-OpenRouter-Title: eirene",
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

pub(super) fn curl(url: &str, timeout: Option<Duration>) -> Command {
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

#[cfg(test)]
pub(super) fn parse_response(output: &[u8]) -> io::Result<Value> {
    parse_response_for(output, Protocol::Ollama.label())
}

pub(super) fn parse_response_for(output: &[u8], label: &str) -> io::Result<Value> {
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
