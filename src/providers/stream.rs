//! Framing and provider stream decoders. No tool executes until the entire
//! frame sequence, terminal marker and transport status have been checked.
use super::{Protocol, Usage, metrics::Meters, rate_limits::rate_limit_rows};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, BufRead};
use std::time::Duration;

// Provider error text is shown verbatim and matched by the transport's
// compression fallback. Escaping printable characters would corrupt both the
// message and those matches, so only control characters are escaped.
fn sanitize_error_detail(detail: &str) -> String {
    if !detail.chars().any(char::is_control) {
        return detail.to_owned();
    }
    detail
        .chars()
        .map(|ch| {
            if ch.is_control() {
                ch.escape_debug().to_string()
            } else {
                ch.to_string()
            }
        })
        .collect()
}

#[derive(Default)]
pub(super) struct StreamEnd {
    pub(super) text: String,
    pub(super) reasoning: String,
    pub(super) reasoning_field: Option<&'static str>,
    pub(super) reasoning_details: Vec<Value>,
    pub(super) response_items: Vec<Value>,
    pub(super) status: Option<u16>,
    pub(super) turn_state: Option<String>,
    pub(super) provider_error: Option<String>,
    pub(super) done: bool,
    pub(super) usage: Usage,
    pub(super) retry_after: Option<Duration>,
    pub(super) transient: bool,
    pub(super) permanent: bool,
    pub(super) malformed_calls: bool,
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
            && matches!(
                field.as_str(),
                "text" | "summary" | "data" | "signature" | "encrypted"
            )
            && let Some(part) = part.as_str()
        {
            existing.push_str(part);
        } else if !part.is_null() || !slot.contains_key(field) {
            slot.insert(field.clone(), part.clone());
        }
    }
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

impl StreamEnd {
    pub(super) fn check_for(&self, protocol: Protocol, url: &str) -> io::Result<()> {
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

#[derive(Default)]
struct Decoder {
    end: StreamEnd,
    meters: Meters,
    /// Separate interleaved calls and signed blocks, then restore model order.
    items: BTreeMap<u64, Value>,
    partial_inputs: HashMap<u64, String>,
    seen_text: HashMap<(u64, u64), String>,
    last_index: Option<u64>,
    ollama_prefix: String,
    ollama_thinking: bool,
    tool_finish: bool,
    has_call: bool,
}

// A provider can interleave candidate deltas in separate frames. Executing
// actions from a second candidate would combine two alternative plans.
fn first_choice(items: &Value) -> Option<&Value> {
    let rows = items.as_array()?;
    rows.iter()
        .find(|row| row["index"] == 0)
        .or_else(|| rows.first().filter(|row| row["index"].is_null()))
}

impl Decoder {
    fn error(&mut self, value: &Value) {
        let detail = value.as_str().or_else(|| value["message"].as_str());
        let kind = value["code"].as_str().or_else(|| value["type"].as_str());
        if kind.is_none() && detail.is_none() {
            return;
        }
        let info = sanitize_error_detail(detail.unwrap_or("provider request failed"));
        self.end.provider_error = Some(match kind {
            Some("context_length_exceeded" | "context_window_exceeded" | "prompt_too_long") => {
                format!("context_length_exceeded: {info}")
            }
            Some("insufficient_quota" | "billing_hard_limit_reached" | "credits_exhausted") => {
                self.end.permanent = true;
                info
            }
            Some(
                "rate_limit_exceeded"
                | "overloaded_error"
                | "server_error"
                | "temporarily_unavailable",
            ) => {
                self.end.transient = true;
                info
            }
            _ => info,
        });
    }

    fn emit(
        &mut self,
        text: &str,
        on_text: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if !text.is_empty() {
            self.end.text.push_str(text);
            on_text(text)?;
        }
        Ok(())
    }

    fn frame(
        &mut self,
        protocol: Protocol,
        responses: bool,
        event: &str,
        frame: &Value,
        on_text: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if !frame["error"].is_null() {
            self.error(&frame["error"]);
        }
        self.meters.update(protocol, responses, frame);
        if responses {
            self.responses(event, frame, on_text)
        } else if protocol == Protocol::Gemini {
            self.gemini(frame, on_text)
        } else if protocol.uses_anthropic() {
            self.anthropic(frame, on_text)
        } else if protocol.uses_ollama() {
            self.ollama(frame, on_text)
        } else {
            self.chat(frame, on_text)
        }
    }

    fn finish_reason(&mut self, reason: &str) {
        match reason {
            "length"
            | "max_tokens"
            | "max_output_tokens"
            | "MAX_TOKENS"
            | "model_context_window_exceeded" => self.end.usage.truncated = true,
            "context_length_exceeded" => {
                self.end.provider_error = Some("Provider context window exceeded".into())
            }
            // eirene declares only client tools. Server tool pauses require a
            // separate, stateful provider container that has not been enabled.
            "pause_turn" => {
                self.end.provider_error = Some(
                    "Provider paused a server tool turn. Only client tools are enabled.".into(),
                )
            }
            "tool_calls" | "function_call" | "tool_use" => self.tool_finish = true,
            "content_filter" | "sensitive" | "refusal" => {
                self.end.provider_error = Some("Provider declined the response".into())
            }
            "error" | "failed" => {
                self.end
                    .provider_error
                    .get_or_insert_with(|| "Provider failed during generation".into());
            }
            _ => {}
        }
    }

    fn chat(
        &mut self,
        frame: &Value,
        on_text: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(choice) = first_choice(&frame["choices"]) else {
            return Ok(());
        };
        let delta = if choice["delta"].is_object() {
            &choice["delta"]
        } else {
            &choice["message"]
        };
        if let Some((field, text)) = ["reasoning_content", "reasoning", "reasoning_text"]
            .into_iter()
            .find_map(|key| {
                delta[key]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|text| (key, text))
            })
        {
            self.end.reasoning_field.get_or_insert(field);
            self.end.reasoning.push_str(text);
        }
        for detail in delta["reasoning_details"].as_array().into_iter().flatten() {
            merge_reasoning_detail(&mut self.end.reasoning_details, detail);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            let mut ids = HashSet::new();
            for (position, call) in calls.iter().enumerate() {
                if calls.len() > 1
                    && let Some(id) = call["id"].as_str().filter(|id| !id.is_empty())
                    && !ids.insert(id)
                {
                    self.end.malformed_calls = true;
                    continue;
                }
                self.chat_fragment(call, position as u64, calls.len() > 1);
            }
            if calls.len() > 1 {
                // A following anonymous fragment cannot identify its owner
                // by proximity after an event containing several calls.
                self.last_index = None;
            }
        } else if delta["function_call"].is_object() {
            self.chat_fragment(
                &json!({"index":0,"function":delta["function_call"]}),
                0,
                false,
            );
        }
        if let Some(text) = delta["content"]
            .as_str()
            .or_else(|| delta["refusal"].as_str())
        {
            self.emit(text, on_text)?;
        }
        if let Some(reason) = choice["finish_reason"].as_str().filter(|s| !s.is_empty()) {
            self.finish_reason(reason);
            self.end.done = true;
        }
        Ok(())
    }

    fn chat_fragment(&mut self, call: &Value, position: u64, parallel: bool) {
        self.has_call = true;
        let id = call["id"].as_str().filter(|s| !s.is_empty());
        let explicit = call["index"].as_u64();
        if (!parallel
            && id.is_none()
            && explicit.is_none()
            && self.items.len() > 1
            && self.last_index.is_none())
            || (!call["type"].is_null() && call["type"] != "function")
            || (!call["index"].is_null() && explicit.is_none())
        {
            self.end.malformed_calls = true;
            return;
        }
        let matched = id.and_then(|id| {
            self.items
                .iter()
                .find_map(|(i, row)| (row["id"] == id).then_some(*i))
        });
        if explicit.zip(matched).is_some_and(|(a, b)| a != b) {
            self.end.malformed_calls = true;
            return;
        }
        let index = explicit.or(matched).unwrap_or_else(|| {
            let slot = if parallel {
                position
            } else {
                self.last_index.unwrap_or(0)
            };
            let Some(current) = self.items.get(&slot) else {
                return slot;
            };
            if id.is_some() && current["id"].is_string() {
                self.items
                    .last_key_value()
                    .map_or(slot, |(key, _)| key.saturating_add(1))
            } else {
                slot
            }
        });
        self.last_index = Some(index);
        let current = self.items.entry(index).or_insert_with(|| {
            json!({
                "type":"function", "function":{"name":"","arguments":""}
            })
        });
        if let Some(id) = id {
            if current["id"].is_string() && current["id"] != id {
                self.end.malformed_calls = true;
                return;
            }
            current["id"] = json!(id);
        }
        if !call["extra_content"].is_null() {
            current["extra_content"] = call["extra_content"].clone();
        }
        if let Some(fragment) = call["function"]["name"].as_str()
            && let Value::String(name) = &mut current["function"]["name"]
        {
            if fragment.starts_with(name.as_str()) {
                *name = fragment.to_owned();
            } else {
                name.push_str(fragment);
            }
        }
        if let Value::String(args) = &mut current["function"]["arguments"] {
            match &call["function"]["arguments"] {
                Value::String(fragment) => args.push_str(fragment),
                Value::Null => {}
                object if object.is_object() && args.is_empty() => *args = object.to_string(),
                _ => self.end.malformed_calls = true,
            }
        }
    }

    fn ollama(
        &mut self,
        frame: &Value,
        on_text: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        let message = &frame["message"];
        self.end
            .reasoning
            .push_str(message["thinking"].as_str().unwrap_or_default());
        let content = message["content"].as_str().unwrap_or_default();
        // Some local templates stream a leading <think> block in content.
        // Match across chunks without scanning code examples in the answer.
        if self.end.text.is_empty() {
            self.ollama_prefix.push_str(content);
            loop {
                let pending = self.ollama_prefix.trim_start();
                if self.ollama_thinking {
                    let Some((_, rest)) = pending.split_once("</think>") else {
                        // Only a partial closing tag needs to survive the next frame.
                        self.ollama_prefix = pending
                            .rfind('<')
                            .map(|i| &pending[i..])
                            .filter(|tail| "</think>".starts_with(tail))
                            .unwrap_or_default()
                            .into();
                        break;
                    };
                    self.ollama_prefix = rest.trim_start().into();
                    self.ollama_thinking = false;
                } else if let Some(rest) = pending.strip_prefix("<think>") {
                    self.ollama_prefix = rest.into();
                    self.ollama_thinking = true;
                } else {
                    if frame["done"] == true || !"<think>".starts_with(pending) {
                        let answer = std::mem::take(&mut self.ollama_prefix);
                        self.emit(&answer, on_text)?;
                    }
                    break;
                }
            }
        } else {
            self.emit(content, on_text)?;
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            self.has_call = true;
            self.end.response_items.push(call.clone());
        }
        if frame["done"] == true {
            self.end.done = true;
            if let Some(reason) = frame["done_reason"].as_str() {
                self.finish_reason(reason);
            }
        }
        Ok(())
    }

    fn anthropic(
        &mut self,
        frame: &Value,
        on_text: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        let index = frame["index"].as_u64().unwrap_or(0);
        let delta = &frame["delta"];
        match frame["type"].as_str() {
            Some("content_block_start") if frame["content_block"].is_object() => {
                let block = &frame["content_block"];
                self.has_call |= block["type"] == "tool_use";
                if block["type"] == "text" {
                    self.emit(block["text"].as_str().unwrap_or_default(), on_text)?;
                }
                if self.items.insert(index, block.clone()).is_some() {
                    self.end.malformed_calls = true;
                }
            }
            Some("content_block_delta") => match delta["type"].as_str() {
                Some("input_json_delta") => {
                    let Some(partial) = delta["partial_json"].as_str() else {
                        self.end.malformed_calls = true;
                        return Ok(());
                    };
                    if !self.items.get(&index).is_some_and(|item| {
                        matches!(item["type"].as_str(), Some("tool_use" | "server_tool_use"))
                    }) {
                        self.end.malformed_calls = true;
                        return Ok(());
                    }
                    self.partial_inputs
                        .entry(index)
                        .or_default()
                        .push_str(partial);
                }
                Some(kind @ ("text_delta" | "thinking_delta" | "signature_delta")) => {
                    let field = match kind {
                        "thinking_delta" => "thinking",
                        "signature_delta" => "signature",
                        _ => "text",
                    };
                    if let Some(fragment) = delta[field].as_str() {
                        if field == "text" {
                            self.emit(fragment, on_text)?;
                        }
                        if let Some(block) = self.items.get_mut(&index) {
                            if let Value::String(content) = &mut block[field] {
                                content.push_str(fragment);
                            } else {
                                block[field] = json!(fragment);
                            }
                        }
                    }
                }
                _ => {}
            },
            Some("message_delta") => {
                if let Some(reason) = delta["stop_reason"].as_str() {
                    self.finish_reason(reason);
                }
            }
            Some("message_stop") => self.end.done = true,
            _ => {}
        }
        Ok(())
    }

    fn gemini(
        &mut self,
        frame: &Value,
        on_text: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if frame["promptFeedback"]["blockReason"].is_string() {
            self.end.provider_error = Some("Gemini declined the prompt".into());
            return Ok(());
        }
        // Candidates are alternatives, not extra commands to execute.
        let Some(candidate) = first_choice(&frame["candidates"]) else {
            return Ok(());
        };
        for part in candidate["content"]["parts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            self.has_call |= part["functionCall"].is_object();
            if part["thought"] != true {
                self.emit(part["text"].as_str().unwrap_or_default(), on_text)?;
            }
            // Never merge or rewrite parts carrying a function or signature.
            let plain = |part: &Value| {
                part.as_object().is_some_and(|fields| fields.len() == 1) && part["text"].is_string()
            };
            if plain(part)
                && let Some(previous) = self.end.response_items.last_mut().filter(|p| plain(p))
                && let Value::String(text) = &mut previous["text"]
            {
                text.push_str(part["text"].as_str().unwrap_or_default());
            } else {
                self.end.response_items.push(part.clone());
            }
        }
        if let Some(reason) = candidate["finishReason"].as_str().filter(|s| !s.is_empty()) {
            match reason {
                "STOP" => {}
                "MAX_TOKENS" => self.finish_reason(reason),
                "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "TOO_MANY_TOOL_CALLS" => {
                    self.end.malformed_calls = true
                }
                _ => self.end.provider_error = Some("Gemini did not complete the response".into()),
            }
            self.end.done = true;
        }
        Ok(())
    }
    fn responses(
        &mut self,
        event: &str,
        frame: &Value,
        on_text: &mut impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        let kind = frame["type"].as_str().unwrap_or(event);
        let response = &frame["response"];
        let item = &frame["item"];
        let id = frame["item_id"].as_str().or_else(|| item["id"].as_str());
        let call_id = frame["call_id"]
            .as_str()
            .or_else(|| item["call_id"].as_str());
        let explicit = frame["output_index"].as_u64();
        let matched = self.items.iter().find_map(|(i, row)| {
            (id.is_some_and(|id| row["id"] == id) || call_id.is_some_and(|id| row["call_id"] == id))
                .then_some(*i)
        });
        if explicit.zip(matched).is_some_and(|(a, b)| a != b)
            || explicit
                .and_then(|index| self.items.get(&index))
                .is_some_and(|row| {
                    id.is_some_and(|id| row["id"].is_string() && row["id"] != id)
                        || call_id
                            .is_some_and(|id| row["call_id"].is_string() && row["call_id"] != id)
                })
        {
            self.end.malformed_calls = true;
            return Ok(());
        }
        let arguments = kind.starts_with("response.function_call_arguments.");
        if arguments
            && explicit.is_none()
            && matched.is_none()
            && (id.is_some() || call_id.is_some() || self.items.len() != 1)
        {
            self.end.malformed_calls = true;
            return Ok(());
        }
        let index = explicit.or(matched).unwrap_or_else(|| {
            if kind == "response.output_item.added"
                || (kind == "response.output_item.done" && (id.is_some() || call_id.is_some()))
            {
                self.items
                    .last_key_value()
                    .map_or(0, |(index, _)| index.saturating_add(1))
            } else if arguments {
                self.items.first_key_value().map_or(0, |(index, _)| *index)
            } else {
                0
            }
        });
        let part = frame["content_index"].as_u64().unwrap_or(0);
        let end = &mut self.end;
        let mut publish = |text: &str| {
            end.text.push_str(text);
            on_text(text)
        };
        match kind {
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(text) = frame["delta"].as_str().filter(|s| !s.is_empty()) {
                    responses_text(&mut self.seen_text, index, part, text, true, &mut publish)?;
                }
            }
            "response.output_text.done" | "response.refusal.done" => {
                if let Some(text) = frame["text"].as_str().or_else(|| frame["refusal"].as_str()) {
                    responses_text(&mut self.seen_text, index, part, text, false, &mut publish)?;
                }
            }
            "response.output_item.added" | "response.output_item.done" if item.is_object() => {
                if kind.ends_with(".done") {
                    responses_item_text(&mut self.seen_text, index, item, &mut publish)?;
                }
                if let Some(previous) = self.items.get_mut(&index) {
                    if previous["call_id"].is_string()
                        && item["call_id"].is_string()
                        && previous["call_id"] != item["call_id"]
                    {
                        self.end.malformed_calls = true;
                    }
                    // Some compatible gateways omit the arguments from .done.
                    // Merge final fields over the buffered deltas in that case.
                    previous
                        .as_object_mut()
                        .expect("item is an object")
                        .extend(item.as_object().unwrap().clone());
                } else {
                    self.items.insert(index, item.clone());
                }
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                if let Some(call) = self
                    .items
                    .get_mut(&index)
                    .filter(|row| row["type"] == "function_call")
                {
                    if let Some(arguments) = frame["arguments"].as_str() {
                        call["arguments"] = json!(arguments);
                    } else if let Some(delta) = frame["delta"].as_str() {
                        if let Value::String(arguments) = &mut call["arguments"] {
                            arguments.push_str(delta);
                        } else {
                            call["arguments"] = json!(delta);
                        }
                    }
                } else {
                    self.end.malformed_calls = true;
                }
            }
            "response.completed" | "response.incomplete" => {
                let reason = response["incomplete_details"]["reason"].as_str();
                if matches!(reason, Some("max_output_tokens" | "max_tokens" | "length")) {
                    end.usage.truncated = true;
                    end.done = true;
                } else if kind == "response.completed"
                    && (response["status"] == "completed" || response["status"].is_null())
                {
                    if let Some(items) = response["output"]
                        .as_array()
                        .filter(|items| !items.is_empty())
                    {
                        self.items.clear();
                        end.response_items = items.clone();
                        for (i, item) in items.iter().enumerate() {
                            responses_item_text(&mut self.seen_text, i as u64, item, &mut publish)?;
                        }
                    }
                    end.done = true;
                } else {
                    end.provider_error = Some(sanitize_error_detail(
                        reason.unwrap_or("response did not complete"),
                    ));
                }
            }
            "error" | "response.failed" | "response.cancelled" => {
                let error = if !response["error"].is_null() {
                    &response["error"]
                } else if !frame["error"].is_null() {
                    &frame["error"]
                } else {
                    frame
                };
                self.error(error);
                self.end
                    .provider_error
                    .get_or_insert_with(|| "Response did not complete".into());
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(mut self, protocol: Protocol, headers: &HashMap<String, u64>) -> StreamEnd {
        for (index, mut item) in self.items {
            if let Some(raw) = self.partial_inputs.remove(&index)
                && (!raw.is_empty() || !item["input"].is_object())
            {
                match serde_json::from_str::<Value>(&raw) {
                    Ok(value) if value.is_object() => item["input"] = value,
                    _ => self.end.malformed_calls = true,
                }
            }
            self.end.response_items.push(item);
        }
        if !self.partial_inputs.is_empty() || (self.tool_finish && !self.has_call) {
            self.end.malformed_calls = true;
        }
        let truncated = self.end.usage.truncated;
        self.end.usage = self.meters.finish(protocol);
        self.end.usage.truncated = truncated;
        if matches!(self.end.status, Some(200..=299)) {
            self.end.usage.rate_limits = rate_limit_rows(headers);
        }
        self.end.retry_after = headers
            .get("retry-after-ms")
            .copied()
            .map(Duration::from_millis)
            .or_else(|| headers.get("retry-after").copied().map(Duration::from_secs));
        self.end
    }
}

pub(super) fn read_provider_stream_with_shape(
    mut reader: impl BufRead,
    protocol: Protocol,
    responses: bool,
    mut on_text: impl FnMut(&str) -> io::Result<()>,
    mut on_usage: impl FnMut(Usage),
) -> io::Result<StreamEnd> {
    let mut decoder = Decoder::default();
    let mut headers = HashMap::new();
    let mut buffer = Vec::new();
    let mut pending = String::new();
    let mut event = String::new();
    let mut malformed = false;
    loop {
        buffer.clear();
        if reader.read_until(b'\n', &mut buffer)? == 0 {
            break;
        }
        let Ok(line) = std::str::from_utf8(&buffer) else {
            // A disconnected UTF-8 stream can end mid-code point.
            malformed = true;
            continue;
        };
        let line = line.trim();
        if line.is_empty() {
            if !pending.is_empty() {
                malformed = true;
                pending.clear();
            }
            event.clear();
            continue;
        }
        if let Some(code) = line.strip_prefix("HTTP_STATUS=") {
            decoder.end.status = code.parse::<u16>().ok();
            continue;
        }
        // This is curl's write-out trailer, never an SSE event. Keep the
        // opaque routing token out of transcripts and provider error text.
        if protocol == Protocol::ChatGptPlan
            && let Some(value) = line.strip_prefix("TURN_STATE=")
        {
            if matches!(decoder.end.status, Some(200..=299))
                && (1..=4096).contains(&value.len())
                && value.bytes().all(|b| b.is_ascii_graphic())
            {
                decoder.end.turn_state = Some(value.to_owned());
            }
            continue;
        }
        if let Some((name, value)) = line
            .strip_prefix("RATE_HEADER ")
            .and_then(|line| line.split_once('='))
        {
            if (1..=18).contains(&value.len())
                && value.bytes().all(|byte| byte.is_ascii_digit())
                && let Ok(value) = value.parse()
            {
                headers.insert(name.to_owned(), value);
            }
            continue;
        }
        if let Some(name) = line.strip_prefix("event:") {
            event = name.trim().to_owned();
            continue;
        }
        let data = if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if data == "[DONE]" {
                if !responses
                    && !protocol.uses_anthropic()
                    && !protocol.uses_ollama()
                    && !matches!(protocol, Protocol::Gemini | Protocol::DeepSeek)
                {
                    decoder.end.done = true;
                }
                continue;
            }
            if data.is_empty() {
                continue;
            }
            data
        } else if line.starts_with('{') || !pending.is_empty() || protocol.uses_ollama() {
            line
        } else {
            continue;
        };
        // Most events are single-line JSON. A folded SSE event or pretty JSON
        // error body may be split across lines, and contains no partial action.
        let record = if pending.is_empty() {
            data
        } else {
            pending.push('\n');
            pending.push_str(data);
            &pending
        };
        let value: Value = match serde_json::from_str(record) {
            Ok(value) => value,
            Err(error) if error.is_eof() && pending.len() < 1_048_576 => {
                if pending.is_empty() {
                    pending.push_str(data);
                }
                continue;
            }
            Err(_) => {
                malformed = true;
                pending.clear();
                continue;
            }
        };
        pending.clear();
        let before = decoder.meters;
        decoder.frame(protocol, responses, &event, &value, &mut on_text)?;
        if decoder.meters != before {
            on_usage(decoder.meters.finish(protocol));
        }
    }
    // Never dispatch an apparently complete prefix after a bad later frame.
    // The transport can safely retry the same unmodified request.
    decoder.end.done &= !malformed && pending.is_empty();
    Ok(decoder.finish(protocol, &headers))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn stream(protocol: Protocol, source: &str) -> StreamEnd {
        let responses = matches!(protocol, Protocol::Xai | Protocol::ChatGptPlan);
        let mut visible = String::new();
        let reply = read_provider_stream_with_shape(
            source.as_bytes(),
            protocol,
            responses,
            |chunk| {
                visible.push_str(chunk);
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(visible, reply.text);
        assert!(!visible.contains("private"));
        reply
    }

    #[test]
    fn chatgpt_routing_only_accepts_bounded_success_trailers() {
        let route = |source| stream(Protocol::ChatGptPlan, source).turn_state;
        assert_eq!(
            route("HTTP_STATUS=200\nTURN_STATE=opaque+/=").as_deref(),
            Some("opaque+/=")
        );
        assert!(route("HTTP_STATUS=401\nTURN_STATE=untrusted").is_none());
        assert!(route("HTTP_STATUS=200\nTURN_STATE=a\rb").is_none());
        assert!(route(&format!("HTTP_STATUS=200\nTURN_STATE={}", "x".repeat(4097))).is_none());
    }

    #[test]
    fn ollama_only_streams_the_answer() {
        let reply = stream(
            Protocol::Ollama,
            r#"{"message":{"thinking":"private","content":"<thi"}}
{"message":{"content":"nk>private</th"}}
{"message":{"content":"ink>OK"}}
{"done":true,"prompt_eval_count":4657,"eval_count":18}
HTTP_STATUS=200"#,
        );
        assert_eq!(reply.text, "OK");
        assert_eq!(reply.usage.input_tokens, 4657);
        assert_eq!(reply.usage.output_tokens, 18);
    }

    #[test]
    fn ollama_rejected_request_errors_stay_verbatim_for_the_transport_fallback() {
        let reply = stream(
            Protocol::Ollama,
            r#"{"error":"invalid character '(' looking for beginning of value"}
HTTP_STATUS=400"#,
        );
        let error = reply.provider_error.as_deref().unwrap_or_default();
        // A server that cannot decompress a compressed request body reports
        // the first offending byte as a JSON syntax error. The transport
        // retries such a request uncompressed, so the stored message must
        // keep the server's exact text without escaping.
        assert_eq!(
            error,
            "invalid character '(' looking for beginning of value"
        );
        assert!(error.contains("looking for beginning of value"));
        assert!(!error.contains('\\'));
    }

    #[test]
    fn compatible_stream_matches_id_before_falling_back_to_position() {
        let reply = stream(
            Protocol::HuggingFace,
            r#"data: {"choices":[{"delta":{"reasoning":"private","tool_calls":[{"id":"a","function":{"name":"re","arguments":"{\"path\":"}},{"id":"b","function":{"name":"grep","arguments":"{\"pattern\":"}}]}}]}
data: {"choices":[{"delta":{"tool_calls":[{"id":"b","function":{"arguments":"\"word\"}"}}]}}]}
data: {"choices":[{"delta":{"tool_calls":[{"id":"a","function":{"name":"ad","arguments":"\"file\"}"}}]},"finish_reason":"tool_calls"}]}
HTTP_STATUS=200"#,
        );
        assert!(reply.done && !reply.malformed_calls);
        assert_eq!(reply.response_items.len(), 2);
        assert_eq!(reply.response_items[0]["function"]["name"], "read");
        assert_eq!(
            reply.response_items[0]["function"]["arguments"],
            r#"{"path":"file"}"#
        );
        assert_eq!(
            reply.response_items[1]["function"]["arguments"],
            r#"{"pattern":"word"}"#
        );
        assert_eq!(reply.reasoning_field, Some("reasoning"));
    }

    #[test]
    fn missing_stream_frames_and_conflicting_ids_are_never_actionable() {
        let malformed = stream(
            Protocol::OpenAi,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"write","arguments":"{}"}}]}}]}
data: {bad frame}
data: [DONE]
HTTP_STATUS=200"#,
        );
        assert!(!malformed.done);
        let collision = stream(
            Protocol::OpenAi,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"write","arguments":"{}"}},{"index":1,"id":"a","function":{"name":"write","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}
HTTP_STATUS=200"#,
        );
        assert!(collision.malformed_calls);
        let missing = stream(
            Protocol::OpenAi,
            r#"data: {"choices":[{"finish_reason":"tool_calls"}]}
HTTP_STATUS=200"#,
        );
        assert!(missing.malformed_calls);
    }

    #[test]
    fn alternate_chat_choices_and_ambiguous_fragments_cannot_trigger_tools() {
        let reply = stream(
            Protocol::OpenAi,
            r#"data: {"choices":[{"index":1,"delta":{"tool_calls":[{"id":"alt","function":{"name":"write","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}
data: {"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}
HTTP_STATUS=200"#,
        );
        assert_eq!(reply.text, "ok");
        assert!(reply.response_items.is_empty());
        let ambiguous = stream(
            Protocol::CustomOpenAi,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"a","function":{"name":"edit"}},{"id":"b","function":{"name":"write"}}]}}]}
data: {"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"{}"}}]},"finish_reason":"tool_calls"}]}
HTTP_STATUS=200"#,
        );
        assert!(ambiguous.malformed_calls);
    }

    #[test]
    fn responses_correlates_by_call_id_and_rejects_mismatched_item_ids() {
        let reply = stream(
            Protocol::ChatGptPlan,
            r#"data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"c1","name":"read","arguments":"{}"}}
data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"c2","name":"read","arguments":"{}"}}
data: {"type":"response.completed","response":{"status":"completed"}}
HTTP_STATUS=200"#,
        );
        assert_eq!(reply.response_items.len(), 2);
        assert!(!reply.malformed_calls);
        let invalid = stream(
            Protocol::Xai,
            r#"data: {"type":"response.output_item.added","output_index":1,"item":{"id":"a","type":"function_call","call_id":"c1","name":"write","arguments":""}}
data: {"type":"response.function_call_arguments.delta","output_index":1,"item_id":"other","delta":"{}"}
data: {"type":"response.completed","response":{"status":"completed"}}
HTTP_STATUS=200"#,
        );
        assert!(invalid.malformed_calls);
    }

    #[test]
    fn anthropic_output_exhaustion_and_server_pauses_do_not_signal_success() {
        let limited = stream(
            Protocol::Anthropic,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}
data: {"type":"message_stop"}
HTTP_STATUS=200"#,
        );
        assert!(limited.done && limited.usage.truncated);
        let paused = stream(
            Protocol::Anthropic,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"pause_turn"}}
data: {"type":"message_stop"}
HTTP_STATUS=200"#,
        );
        assert!(paused.provider_error.is_some());
    }

    #[test]
    fn folded_events_and_raw_error_codes_are_supported() {
        let successful = stream(
            Protocol::CustomOpenAi,
            r#"data: {"choices":[
data: {"message":{"content":"ok"},"finish_reason":"stop"}]}

HTTP_STATUS=200"#,
        );
        assert!(successful.done);
        assert_eq!(successful.text, "ok");
        let failure = stream(
            Protocol::OpenAi,
            r#"{
"error": {
"code":"context_length_exceeded",
"message":"excessive tokens"
}}
HTTP_STATUS=400"#,
        );
        let error = failure
            .check_for(Protocol::OpenAi, "https://example.invalid")
            .unwrap_err();
        assert!(crate::turn::context_overflow(&error));
    }

    #[test]
    fn responses_reassembles_sparse_parallel_argument_fragments_and_private_items() {
        let reply = stream(
            Protocol::ChatGptPlan,
            r#"data: {"type":"response.output_item.done","output_index":0,"item":{"id":"r","type":"reasoning","encrypted_content":"private","summary":[]}}
data: {"type":"response.output_item.added","output_index":2,"item":{"id":"i2","type":"function_call","call_id":"c2","name":"read","arguments":""}}
data: {"type":"response.output_item.added","output_index":1,"item":{"id":"i1","type":"function_call","call_id":"c1","name":"read"}}
data: {"type":"response.function_call_arguments.delta","item_id":"i2","delta":"{\"path\":"}
data: {"type":"response.function_call_arguments.done","item_id":"i1","arguments":"{\"path\":\"a\"}"}
data: {"type":"response.function_call_arguments.delta","item_id":"i2","delta":"\"b\"}"}
data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":120,"output_tokens":22,"output_tokens_details":{"reasoning_tokens":11}}}}
HTTP_STATUS=200"#,
        );
        assert!(reply.done && !reply.malformed_calls);
        assert_eq!(reply.response_items.len(), 3);
        assert_eq!(reply.response_items[0]["encrypted_content"], "private");
        assert_eq!(reply.response_items[1]["arguments"], r#"{"path":"a"}"#);
        assert_eq!(reply.response_items[2]["arguments"], r#"{"path":"b"}"#);
        assert_eq!(reply.usage.reasoning_tokens, Some(11));
    }

    #[test]
    fn responses_terminal_snapshot_does_not_duplicate_deltas() {
        let reply = stream(
            Protocol::Xai,
            r#"data: {"type":"response.output_text.delta","delta":"hel"}
data: {"type":"response.output_text.done","text":"hello"}
data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"hello!"}]}]}}
HTTP_STATUS=200"#,
        );
        assert_eq!(reply.text, "hello!");
        let reply = stream(
            Protocol::ChatGptPlan,
            r#"data: {"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":10,"output_tokens":2}}}
HTTP_STATUS=200"#,
        );
        assert!(reply.done && reply.usage.truncated);
        assert_eq!(reply.usage.total_tokens, Some(12));
    }

    #[test]
    fn anthropic_preserves_thinking_and_rejects_bad_json_fragments() {
        let reply = stream(
            Protocol::Anthropic,
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private"}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed"}}
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"a","name":"act","input":{}}}
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{"}}
data: {"type":"message_stop"}
HTTP_STATUS=200"#,
        );
        assert!(reply.malformed_calls);
        assert_eq!(reply.response_items[0]["signature"], "signed");
        assert_eq!(reply.response_items[0]["thinking"], "private");
    }

    #[test]
    fn gemini_uses_one_candidate_and_honors_safety_and_malformed_reasons() {
        let reply = stream(
            Protocol::Gemini,
            r#"data: {"candidates":[{"content":{"parts":[{"text":"private","thought":true},{"text":"ok"}]},"finishReason":"STOP"},{"content":{"parts":[{"functionCall":{"name":"write"}}]}}]}
HTTP_STATUS=200"#,
        );
        assert_eq!(reply.text, "ok");
        assert_eq!(reply.response_items.len(), 2);
        let blocked = stream(
            Protocol::Gemini,
            r#"data: {"promptFeedback":{"blockReason":"SAFETY"}}
HTTP_STATUS=200"#,
        );
        assert!(blocked.provider_error.is_some());
        let malformed = stream(
            Protocol::Gemini,
            r#"data: {"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}]}
HTTP_STATUS=200"#,
        );
        assert!(malformed.malformed_calls && malformed.done);
    }

    #[test]
    fn transient_and_permanent_provider_errors_are_distinct() {
        let quota = stream(
            Protocol::OpenAi,
            r#"{"error":{"code":"insufficient_quota","message":"quota depleted"}}
HTTP_STATUS=429
RATE_HEADER retry-after=30"#,
        );
        assert!(quota.permanent);
        assert_eq!(quota.retry_after, Some(Duration::from_secs(30)));
        let overload = stream(
            Protocol::Anthropic,
            r#"data: {"type":"error","error":{"type":"overloaded_error","message":"try later"}}
HTTP_STATUS=200
RATE_HEADER retry-after-ms=950"#,
        );
        assert!(overload.transient);
        assert_eq!(overload.retry_after, Some(Duration::from_millis(950)));
    }
}
