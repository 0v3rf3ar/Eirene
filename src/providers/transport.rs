//! HTTP transport, cancellation and bounded recovery. Completed tools are
//! outside this retry boundary. Retried text is reconciled before publication.
use super::{
    Cancellation, PromptOptions, Protocol, Usage,
    anthropic::{ANTHROPIC_FAST_COOLDOWN, anthropic_fast_cooling},
    chatgpt, deadline_error,
    http::{
        RequestBodyFile, RequestEncoding, authenticated, finish_transfer, provider_curl,
        redact_error, retryable_transport,
    },
    rate_limits::{RATE_LIMIT_KINDS, rate_header_pairs},
    request::Target,
    stream::{StreamEnd, read_provider_stream_with_shape},
};
use serde_json::Value;
use std::io::{self, BufReader, Write};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

type Publish<'a> = &'a mut dyn FnMut(&str) -> io::Result<()>;

pub(super) struct Transport<'a> {
    target: Target,
    api_key: Option<&'a str>,
    options: PromptOptions<'a>,
    cancellation: Option<&'a Cancellation>,
    remaining: &'a dyn Fn() -> Duration,
    attempts: u64,
    prior_usage: Usage,
    // Retain a server-supplied route only within this prompt's tool loop.
    turn_state: Option<String>,
    route_credential: Option<[u8; 32]>,
}

impl<'a> Transport<'a> {
    pub(super) fn new(
        target: Target,
        api_key: Option<&'a str>,
        options: PromptOptions<'a>,
        cancellation: Option<&'a Cancellation>,
        remaining: &'a dyn Fn() -> Duration,
    ) -> Self {
        Self {
            target,
            api_key,
            options,
            cancellation,
            remaining,
            attempts: 0,
            prior_usage: Usage::default(),
            turn_state: None,
            route_credential: None,
        }
    }

    pub(super) fn pending_retries(&self) -> u64 {
        self.attempts.saturating_sub(1)
    }

    fn plan_token(&self) -> io::Result<String> {
        let options = self.options;
        let remaining = self.remaining;
        let cancellation = self.cancellation;
        let mut retries = 0u32;
        loop {
            let result =
                chatgpt::access_token(cancellation, remaining().min(Duration::from_secs(15)));
            match result {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::ConnectionAborted
                    ) && retries < crate::connection::MAX_RETRIES =>
                {
                    if retries == 0
                        && let Some(notice) = options.connection_notice
                    {
                        notice("ChatGPT sign-in service interrupted. Reconnecting…".into());
                    }
                    crate::connection::retry_delay(retries, remaining, cancellation)?;
                    retries = retries.saturating_add(1);
                }
                result => {
                    if result.is_ok()
                        && retries > 0
                        && let Some(notice) = options.connection_notice
                    {
                        notice("ChatGPT sign-in service connection restored.".into());
                    }
                    return result;
                }
            }
        }
    }

    fn transfer(
        &mut self,
        body: &Value,
        compress: Option<RequestEncoding>,
        on_text: Publish<'_>,
    ) -> io::Result<(io::Result<StreamEnd>, ExitStatus, bool)> {
        let options = self.options;
        let protocol = self.target.wire.protocol;
        let responses = self.target.wire.responses;
        let cancellation = self.cancellation;
        let plan_key = (protocol == Protocol::ChatGptPlan)
            .then(|| self.plan_token())
            .transpose()?;
        // Accounts may change during an interactive tool round.
        if let Some(key) = &plan_key {
            let scope = crate::identity::sha256(key.as_bytes());
            if self.route_credential.replace(scope) != Some(scope) {
                self.turn_state = None;
            }
        }
        let api_key = plan_key.as_deref().or(self.api_key);
        let remaining = options.timeout.map(|_| (self.remaining)());
        if let Some(seconds) = options.timeout
            && remaining.is_some_and(|time| time < Duration::from_millis(1))
        {
            return Err(deadline_error(seconds));
        }
        let mut command = provider_curl(protocol, &self.target.url, remaining);
        // Count provider keepalives as activity during long reasoning requests.
        command.args([
            "--speed-limit",
            "1",
            "--speed-time",
            &crate::connection::IDLE_SECONDS.to_string(),
        ]);
        if protocol == Protocol::HuggingFace
            && let Some(id) = options
                .session_id
                .and_then(|id| uuid::Uuid::try_parse(id).ok())
        {
            command.args(["--header", &format!("X-HF-Session-Id: {id}")]);
        }
        if self.target.anthropic_beta && body["speed"] == "fast" {
            command.args(["--header", "anthropic-beta: fast-mode-2026-02-01"]);
        }
        static FORMAT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            let mut write_out = "\nHTTP_STATUS=%{http_code}".to_owned();
            for name in ["retry-after", "retry-after-ms"] {
                write_out.push_str(&format!("\nRATE_HEADER {name}=%header{{{name}}}"));
            }
            for (kind, _) in RATE_LIMIT_KINDS {
                for (remaining, limit) in rate_header_pairs(kind) {
                    for name in [remaining, limit] {
                        write_out.push_str(&format!("\nRATE_HEADER {name}=%header{{{name}}}"));
                    }
                }
            }
            write_out
        });
        let format = if protocol == Protocol::ChatGptPlan {
            static PLAN_FORMAT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
                format!(
                    "{}\nTURN_STATE=%header{{x-codex-turn-state}}",
                    FORMAT.as_str()
                )
            });
            PLAN_FORMAT.as_str()
        } else {
            FORMAT.as_str()
        };
        command.args(["--no-buffer", "--write-out", format]);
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
        let mut input = authenticated(&mut command, protocol, api_key, auth_body)?;
        if protocol == Protocol::ChatGptPlan
            && let Some(config) = &mut input
        {
            chatgpt::append_session_headers(config, options.session_id, self.turn_state.as_deref());
        }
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
        self.attempts = self.attempts.saturating_add(1);
        let mut pipe = child.stdin.take().expect("curl stdin is piped");
        let reader = BufReader::new(child.stdout.take().expect("curl stdout is piped"));
        let prior = &self.prior_usage;
        let transfer = move || {
            pipe.write_all(&input)?;
            drop(pipe);
            read_provider_stream_with_shape(reader, protocol, responses, on_text, |partial| {
                if let Some(progress) = options.progress {
                    let mut snapshot = prior.clone();
                    snapshot.observe(&partial);
                    snapshot.streaming = true;
                    progress(&snapshot);
                }
            })
        };
        let (result, status) = finish_transfer(child, cancellation, transfer)?;
        if let Some(seconds) = options.timeout
            && (self.remaining)().is_zero()
            && status.code() == Some(28)
        {
            return Err(deadline_error(seconds));
        }
        let result = result.map(|mut stream| {
            if let Some(error) = &mut stream.provider_error {
                for secret in plan_key.iter().chain(self.turn_state.iter()) {
                    *error = error.replace(secret, "[redacted]");
                }
            }
            stream
        });
        Ok::<_, io::Error>((result, status, sent_compressed))
    }

    fn reconnecting_transfer(
        &mut self,
        body: &Value,
        compress: Option<RequestEncoding>,
        on_text: Publish<'_>,
    ) -> io::Result<(StreamEnd, bool)> {
        let options = self.options;
        let protocol = self.target.wire.protocol;
        let cancellation = self.cancellation;
        let mut published = String::new();
        let mut retries = 0u32;
        loop {
            // Once text is visible, wait for a complete replacement before emitting more.
            let buffer_retry = !published.is_empty();
            let mut publish = |chunk: &str| {
                if !buffer_retry {
                    on_text(chunk)?;
                    published.push_str(chunk);
                }
                Ok(())
            };
            let (result, status, sent_compressed) = self.transfer(body, compress, &mut publish)?;
            let stream = match result {
                Err(error)
                    if error.kind() == io::ErrorKind::BrokenPipe
                        && retryable_transport(status.code()) =>
                {
                    None
                }
                result => Some(result?),
            };
            // A terminal JSON event can precede a transfer failure. Never
            // dispatch actions until the transport and protocol both finish.
            let complete = status.success()
                && stream.as_ref().is_some_and(|stream| {
                    stream.done
                        && stream.provider_error.is_none()
                        && matches!(stream.status, Some(200..=299))
                });
            let retryable = !complete
                && stream.as_ref().is_none_or(|stream| match stream.status {
                    Some(429 | 529) if body["speed"] == "fast" => false, // downgrade before retry
                    Some(code) if crate::connection::retryable_http(u64::from(code)) => {
                        !stream.permanent
                    }
                    Some(200..=299) => {
                        stream.transient
                            || (stream.provider_error.is_none()
                                && if status.success() {
                                    !stream.done
                                } else {
                                    retryable_transport(status.code())
                                })
                    }
                    Some(0) | None => status.success() || retryable_transport(status.code()),
                    _ => false,
                });
            let hint = stream.as_ref().and_then(|stream| stream.retry_after);
            if retryable
                && retries < crate::connection::MAX_RETRIES
                && hint.is_none_or(|delay| delay <= crate::connection::MAX_RETRY_WAIT)
            {
                if retries == 0
                    && let Some(notice) = options.connection_notice
                {
                    notice(format!(
                        "{} connection interrupted. Reconnecting…",
                        protocol.label()
                    ));
                }
                crate::connection::retry_after(retries, hint, self.remaining, cancellation)
                    .map_err(|error| {
                        if error.kind() == io::ErrorKind::TimedOut {
                            options.timeout.map_or(error, deadline_error)
                        } else {
                            error
                        }
                    })?;
                retries = retries.saturating_add(1);
                continue;
            }
            super::http::check_connection(status)?;
            let stream = stream
                .ok_or_else(|| io::Error::other(format!("provider request failed ({status})")))?;
            if !status.success() && matches!(stream.status, Some(200..=299)) {
                return Err(io::Error::other(format!(
                    "provider transfer did not finish ({status})"
                )));
            }
            if complete && buffer_retry {
                if let Some(suffix) = stream.text.strip_prefix(&published) {
                    if !suffix.is_empty() {
                        on_text(suffix)?;
                    }
                } else {
                    on_text("\n\n[Response restarted after reconnecting.]\n\n")?;
                    on_text(&stream.text)?;
                }
            }
            if complete
                && retries > 0
                && let Some(notice) = options.connection_notice
            {
                notice(format!("{} connection restored.", protocol.label()));
            }
            return Ok((stream, sent_compressed));
        }
    }

    fn send(&mut self, body: &Value, on_text: Publish<'_>) -> io::Result<StreamEnd> {
        let protocol = self.target.wire.protocol;
        let preference = self.target.encoding;
        let (stream, sent_compressed) = self.reconnecting_transfer(body, preference, on_text)?;
        let rejected_encoding = matches!(stream.status, Some(415))
            || stream.status == Some(400)
                && stream.provider_error.as_deref().is_some_and(|error| {
                    let error = error.to_ascii_lowercase();
                    error.contains("unsupported content encoding")
                        || error.contains("content-encoding")
                        || protocol == Protocol::Ollama
                            // A zstd frame starts with the byte 0x28 '(', so a
                            // server that cannot decompress the body reports a
                            // JSON syntax error naming it. Match the stable
                            // tail; the quoted byte must not affect the retry.
                            && error.contains("looking for beginning of value")
                });
        if sent_compressed
            && rejected_encoding
            && stream.text.is_empty()
            && stream.response_items.is_empty()
        {
            self.target.encoding = None;
            self.reconnecting_transfer(body, None, on_text)
                .map(|(stream, _)| stream)
        } else {
            Ok(stream)
        }
    }

    pub(super) fn request(
        &mut self,
        body: &mut Value,
        prior: &Usage,
        on_text: Publish<'_>,
    ) -> io::Result<StreamEnd> {
        self.prior_usage.clone_from(prior);
        let standard = || {
            let mut body = body.clone();
            body.as_object_mut()
                .expect("prompt body is an object")
                .remove("speed");
            body
        };
        let mut stream = if body["speed"] == "fast" && anthropic_fast_cooling() {
            self.send(&standard(), on_text)?
        } else {
            let stream = self.send(body, on_text)?;
            if body["speed"] == "fast"
                && matches!(stream.status, Some(429 | 529))
                && stream.text.is_empty()
            {
                if let Ok(mut deadline) = ANTHROPIC_FAST_COOLDOWN.lock() {
                    *deadline = Some(Instant::now() + Duration::from_secs(60));
                }
                self.send(&standard(), on_text)?
            } else {
                stream
            }
        };
        // Strict compatible servers may reject either optional field. Each
        // retry removes at least one field, including for later tool rounds.
        while self.target.wire.protocol == Protocol::CustomOpenAi
            && matches!(stream.status, Some(400 | 422))
            && stream.text.is_empty()
            && stream.response_items.is_empty()
            && let Some(message) = stream.provider_error.as_deref()
            && let Some(fields) = body.as_object_mut()
        {
            let removed_key =
                message.contains("prompt_cache_key") && fields.remove("prompt_cache_key").is_some();
            let removed_usage = (message.contains("stream_options")
                || message.contains("include_usage"))
                && fields.remove("stream_options").is_some();
            if !removed_key && !removed_usage {
                break;
            }
            stream = self.send(body, on_text)?;
        }
        // Some Messages proxies only accept block-level cache hints.
        if self.target.wire.protocol == Protocol::CustomAnthropic {
            while matches!(stream.status, Some(400 | 422))
                && stream.text.is_empty()
                && stream.response_items.is_empty()
                && stream
                    .provider_error
                    .as_deref()
                    .is_some_and(|e| e.contains("cache_control"))
            {
                if body
                    .as_object_mut()
                    .and_then(|fields| fields.remove("cache_control"))
                    .is_none()
                {
                    let Some(system) = body["system"][0]["text"].as_str() else {
                        break;
                    };
                    body["system"] = serde_json::json!(system);
                }
                stream = self.send(body, on_text)?;
            }
        }
        // A plan endpoint may lag model support. Remove only our optional
        // marker, once for the whole turn, before any output or tool dispatch.
        if self.target.wire.protocol == Protocol::ChatGptPlan
            && matches!(stream.status, Some(400 | 422))
            && stream.text.is_empty()
            && stream.response_items.is_empty()
            && stream
                .provider_error
                .as_deref()
                .is_some_and(|e| e.contains("prompt_cache_breakpoint"))
            && chatgpt::remove_tool_breakpoint(body)
        {
            if std::env::var_os("EIRENE_HARNESS_DIAGNOSTICS").is_some_and(|s| s == "1") {
                eprintln!(
                    "{}",
                    serde_json::json!({"event":"eirene.cache_breakpoint_rejected","status":stream.status})
                );
            }
            stream = self.send(body, on_text)?;
        }
        stream
            .check_for(self.target.wire.protocol, &self.target.url)
            .map_err(|error| redact_error(error, self.api_key))?;
        if self.turn_state.is_none() {
            self.turn_state = stream.turn_state.take();
        }
        stream.usage.retries = self.pending_retries();
        self.attempts = 0;
        Ok::<StreamEnd, io::Error>(stream)
    }
}
