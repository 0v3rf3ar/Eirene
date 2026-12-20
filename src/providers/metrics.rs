//! One provider event can update only part of a request's cumulative counters.
//! Partial snapshots are for display. Only completed requests enter turn totals.
use super::Protocol;
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub(crate) streaming: bool,
    pub cost_usd: Option<f64>,
    pub truncated: bool,
    /// Inclusive input and output. Cached reads and writes are subsets of
    /// input. Reasoning is a subset of output.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub reasoning_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub input_reported: bool,
    pub output_reported: bool,
    pub cache_reported: bool,
    pub requests: u64,
    pub retries: u64,
    pub tool_calls: u64,
    pub invalid_tool_calls: u64,
    pub compactions: u64,
    /// Last effective request input, never a sum over the session.
    pub context_tokens: u64,
    pub context_window: u32,
    pub input_limit: Option<u32>,
    pub context_budget: Option<u32>,
    pub context_estimated: bool,
    pub rate_limits: Vec<String>,
}

impl Usage {
    /// Combine complete request meters. Leave the loop's prepared context
    /// estimate in place when the provider did not return an input count.
    pub(crate) fn observe(&mut self, request: &Self) {
        let first = self.requests == 0;
        let sum = |old: Option<u64>, next: Option<u64>| {
            if first {
                next
            } else {
                old.zip(next).map(|(a, b)| a.saturating_add(b))
            }
        };
        self.requests = self.requests.saturating_add(request.requests);
        self.retries = self.retries.saturating_add(request.retries);
        self.input_tokens = self.input_tokens.saturating_add(request.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(request.output_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(request.cached_input_tokens);
        self.total_tokens = sum(self.total_tokens, request.total_tokens);
        self.reasoning_tokens = sum(self.reasoning_tokens, request.reasoning_tokens);
        self.cache_write_tokens = sum(self.cache_write_tokens, request.cache_write_tokens);
        self.cost_usd = if first {
            request.cost_usd
        } else {
            self.cost_usd
                .zip(request.cost_usd)
                .map(|(a, b)| a + b)
                .filter(|n| n.is_finite())
        };
        self.input_reported = (first || self.input_reported) && request.input_reported;
        self.output_reported = (first || self.output_reported) && request.output_reported;
        self.cache_reported = (first || self.cache_reported) && request.cache_reported;
        if request.context_tokens > 0 {
            self.context_tokens = request.context_tokens;
            self.context_estimated = request.context_estimated;
        }
        self.truncated = request.truncated;
        self.rate_limits.clone_from(&request.rate_limits);
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Meters {
    input: Option<u64>,
    output: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
    reasoning: Option<u64>,
    tool_prompt: Option<u64>,
    total: Option<u64>,
    cost: Option<f64>,
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
}

impl Meters {
    pub(super) fn update(&mut self, protocol: Protocol, responses: bool, frame: &Value) {
        let stats = if responses {
            &frame["response"]["usage"]
        } else if protocol == Protocol::Gemini {
            &frame["usageMetadata"]
        } else if protocol.uses_ollama() {
            frame
        } else if protocol.uses_anthropic() && frame["type"] == "message_start" {
            &frame["message"]["usage"]
        } else {
            &frame["usage"]
        };
        if !stats.is_object() {
            return;
        }
        self.cost = number(&stats["cost"])
            .or_else(|| number(&stats["cost_usd"]))
            .or_else(|| number(&stats["cost_in_usd_ticks"]).map(|n| n / 10_000_000_000.0))
            .or_else(|| {
                let price = &stats["cost"];
                if protocol == Protocol::Perplexity
                    && (price["currency"] == "USD" || price["currency"].is_null())
                {
                    number(&price["total_cost"])
                } else {
                    None
                }
            })
            .or(self.cost);
        self.total = stats["total_tokens"].as_u64().or(self.total);
        if responses {
            self.input = stats["input_tokens"].as_u64().or(self.input);
            self.output = stats["output_tokens"].as_u64().or(self.output);
            self.read = stats["input_tokens_details"]["cached_tokens"]
                .as_u64()
                .or_else(|| stats["input_tokens_details"]["cache_read_input_tokens"].as_u64())
                .or(self.read);
            self.write = stats["input_tokens_details"]["cache_write_tokens"]
                .as_u64()
                .or_else(|| stats["input_tokens_details"]["cache_creation_input_tokens"].as_u64())
                .or(self.write);
            self.reasoning = stats["output_tokens_details"]["reasoning_tokens"]
                .as_u64()
                .or(self.reasoning);
        } else if protocol == Protocol::Gemini {
            self.input = stats["promptTokenCount"].as_u64().or(self.input);
            self.output = stats["candidatesTokenCount"].as_u64().or(self.output);
            self.tool_prompt = stats["toolUsePromptTokenCount"]
                .as_u64()
                .or(self.tool_prompt);
            self.read = stats["cachedContentTokenCount"].as_u64().or(self.read);
            self.reasoning = stats["thoughtsTokenCount"].as_u64().or(self.reasoning);
            self.total = stats["totalTokenCount"].as_u64().or(self.total);
        } else if protocol.uses_ollama() {
            self.input = stats["prompt_eval_count"].as_u64().or(self.input);
            self.output = stats["eval_count"].as_u64().or(self.output);
        } else if protocol.uses_anthropic() {
            self.input = stats["input_tokens"].as_u64().or(self.input);
            self.output = stats["output_tokens"].as_u64().or(self.output);
            self.read = stats["cache_read_input_tokens"].as_u64().or(self.read);
            self.write = stats["cache_creation_input_tokens"].as_u64().or(self.write);
            self.reasoning = stats["output_tokens_details"]["thinking_tokens"]
                .as_u64()
                .or(self.reasoning);
        } else {
            self.input = stats["prompt_tokens"].as_u64().or(self.input);
            self.output = stats["completion_tokens"].as_u64().or(self.output);
            self.read = stats["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .or_else(|| stats["prompt_cache_hit_tokens"].as_u64())
                .or_else(|| stats["cached_tokens"].as_u64())
                .or_else(|| stats["cache_read_input_tokens"].as_u64())
                .or(self.read);
            self.write = stats["prompt_tokens_details"]["cache_write_tokens"]
                .as_u64()
                .or_else(|| stats["cache_created_input_tokens"].as_u64())
                .or_else(|| stats["cache_creation_input_tokens"].as_u64())
                .or(self.write);
            self.reasoning = stats["completion_tokens_details"]["reasoning_tokens"]
                .as_u64()
                .or_else(|| stats["reasoning_tokens"].as_u64())
                .or(self.reasoning);
        }
    }

    pub(super) fn finish(self, protocol: Protocol) -> Usage {
        let read = self.read.unwrap_or(0);
        let write = self.write.unwrap_or(0);
        // Anthropic reports fresh input, Gemini separates tool prompt traffic.
        let input = self.input.map(|n| {
            if protocol.uses_anthropic() {
                n.saturating_add(read).saturating_add(write)
            } else {
                n.saturating_add(self.tool_prompt.unwrap_or(0))
            }
        });
        let reasoning = self.reasoning.unwrap_or(0);
        // Chat-completions usually include thinking in completion_tokens.
        // Some compatible gateways expose visible tokens only. Add reasoning
        // only if the total proves it is separate, or Gemini says so directly.
        let output = self.output.map(|n| {
            if protocol == Protocol::Gemini
                || input.zip(self.total).is_some_and(|(prompt, total)| {
                    prompt.checked_add(n).and_then(|v| v.checked_add(reasoning)) == Some(total)
                })
            {
                n.saturating_add(reasoning)
            } else {
                n
            }
        });
        let cached = read.min(input.unwrap_or(0));
        Usage {
            cost_usd: self.cost,
            requests: 1,
            input_tokens: input.unwrap_or(0),
            output_tokens: output.unwrap_or(0),
            cached_input_tokens: cached,
            cache_write_tokens: self
                .write
                .zip(input)
                .map(|(n, total)| n.min(total - cached)),
            reasoning_tokens: self.reasoning.zip(output).map(|(n, total)| n.min(total)),
            total_tokens: self.total.or_else(|| input?.checked_add(output?)),
            context_tokens: input.unwrap_or(0),
            input_reported: input.is_some(),
            output_reported: output.is_some(),
            cache_reported: self.read.is_some() && input.is_some(),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn usage(protocol: Protocol, frame: Value) -> Usage {
        let mut meters = Meters::default();
        meters.update(
            protocol,
            matches!(protocol, Protocol::Xai | Protocol::ChatGptPlan),
            &frame,
        );
        meters.finish(protocol)
    }

    #[test]
    fn chat_usage_is_inclusive_unless_totals_demonstrate_otherwise() {
        let mut frame = json!({"usage":{"prompt_tokens":70,"completion_tokens":9,
            "prompt_tokens_details":{"cached_tokens":50,"cache_write_tokens":5},
            "completion_tokens_details":{"reasoning_tokens":8},
            "total_tokens":79,"cost":0.0}});
        let current = usage(Protocol::HuggingFace, frame.clone());
        assert_eq!(current.total_tokens, Some(79));
        assert_eq!(current.output_tokens, 9);
        assert_eq!(current.cached_input_tokens, 50);
        assert_eq!(current.cache_write_tokens, Some(5));
        assert_eq!(current.reasoning_tokens, Some(8));
        assert_eq!(current.cost_usd, Some(0.0));
        frame["usage"]["total_tokens"] = json!(87);
        let separate = usage(Protocol::CustomOpenAi, frame);
        assert_eq!(separate.output_tokens, 17);
        assert_eq!(separate.total_tokens, Some(87));
    }

    #[test]
    fn messages_stream_updates_are_cumulative() {
        let mut meters = Meters::default();
        meters.update(Protocol::Anthropic,false,&json!({"type":"message_start","message":{"usage":{
            "input_tokens":10,"cache_read_input_tokens":9,"cache_creation_input_tokens":5,"output_tokens":1}}}));
        meters.update(
            Protocol::Anthropic,
            false,
            &json!({"type":"message_delta","usage":{
            "output_tokens":15,"output_tokens_details":{"thinking_tokens":6}}}),
        );
        let result = meters.finish(Protocol::Anthropic);
        assert_eq!(result.input_tokens, 24);
        assert_eq!(result.output_tokens, 15);
        assert_eq!(result.reasoning_tokens, Some(6));
        assert_eq!(result.cache_write_tokens, Some(5));
        assert_eq!(result.total_tokens, Some(39));
    }

    #[test]
    fn gemini_separates_reasoning_and_tool_prompts() {
        let result = usage(
            Protocol::Gemini,
            json!({"usageMetadata":{
            "promptTokenCount": 13, "toolUsePromptTokenCount": 2,"thoughtsTokenCount": 5,
            "cachedContentTokenCount": 7, "candidatesTokenCount": 4, "totalTokenCount":24}}),
        );
        assert_eq!(result.input_tokens, 15);
        assert_eq!(result.output_tokens, 9);
        assert_eq!(result.total_tokens, Some(24));
        assert_eq!(result.reasoning_tokens, Some(5));
        assert_eq!(result.cached_input_tokens, 7);
    }

    #[test]
    fn latest_prompt_and_missing_meters_do_not_become_cumulative_guesses() {
        let mut total = Usage::default();
        let metered = usage(
            Protocol::Xai,
            json!({"response":{"usage":{"input_tokens":70,
            "input_tokens_details":{"cached_tokens":22},"output_tokens":11,
            "output_tokens_details":{"reasoning_tokens":7},"cost_in_usd_ticks":"50000000"}}}),
        );
        total.observe(&metered);
        total.observe(&metered);
        assert_eq!(total.cost_usd, Some(0.01));
        assert_eq!(total.reasoning_tokens, Some(14));
        assert_eq!(total.context_tokens, 70);
        assert_eq!(total.cached_input_tokens, 44);
        assert_eq!(total.total_tokens, Some(162));
        total.context_estimated = true;
        total.context_tokens = 92;
        total.observe(&usage(Protocol::CustomOpenAi, json!({})));
        assert!(total.context_estimated);
        assert_eq!(total.context_tokens, 92);
        assert_eq!(total.requests, 3);
        assert_eq!(total.total_tokens, None);
        assert_eq!(total.reasoning_tokens, None);
        assert_eq!(total.cost_usd, None);
        assert!(!total.cache_reported);
        assert!(!total.input_reported);
        assert!(!total.output_reported);
    }
}
