//! A request is append-only until the model's actual input budget is under
//! pressure. Never split an assistant/tool exchange or edit signed blocks.
use super::progress::Progress;
use crate::{
    cancellation::Cancellation,
    providers::{ToolResult, Usage},
};
use serde_json::{Value, json};
use std::{collections::HashSet, io};

pub(crate) fn input_budget(window: usize, input: Option<u32>, reply: Option<usize>) -> usize {
    // Don't reserve a model's entire theoretical output capacity on every
    // request. Leave the configured reply room, bounded for small windows,
    // plus a margin for tokenizer and chat-template differences.
    let reserve = reply
        .unwrap_or(window / 10)
        .min(window / 3)
        .max(window / 20);
    window
        .saturating_sub(reserve + window / 20)
        .min(input.filter(|&n| n > 0).map_or(window, |n| n as usize))
}

pub(crate) fn ceiling(
    window: usize,
    input: Option<u32>,
    reply: Option<usize>,
    policy: (bool, Option<u32>),
) -> usize {
    if policy.0 {
        input_budget(window, input, reply).min(policy.1.map_or(window, |n| n as usize))
    } else {
        window
            .saturating_sub(reply.unwrap_or(window / 20).min(window / 3))
            .min(input.map_or(window, |n| n as usize))
    }
}

fn tokens(value: &Value) -> usize {
    match value {
        Value::Array(values) => values.iter().map(tokens).sum::<usize>() + 2,
        Value::Object(map) => {
            if matches!(
                value["type"].as_str(),
                Some("image" | "input_image" | "image_url")
            ) || map.contains_key("inlineData")
            {
                // Pixel tiling and server resampling vary. Use an allowance
                // until we have the provider's measured count for this image.
                return 2048;
            }
            map.iter()
                .map(|(key, value)| {
                    if key == "images" && value.is_array() {
                        return 2048 * value.as_array().unwrap().len();
                    }
                    key.len().div_ceil(3) + 2 + tokens(value)
                })
                .sum::<usize>()
                + 2
        }
        Value::String(s) => s.len().div_ceil(3) + 1,
        _ => 1,
    }
}

fn clipped(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let head = text.floor_char_boundary(limit * 2 / 3);
    let tail = text.ceil_char_boundary(text.len() - limit / 3);
    format!(
        "{}\n[{} bytes omitted under context pressure]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

const REPLY_FIELDS: [&str; 5] = [
    "/max_tokens",
    "/max_output_tokens",
    "/max_completion_tokens",
    "/generationConfig/maxOutputTokens",
    "/options/num_predict",
];

#[derive(Default)]
struct Exchange {
    start: usize,
    notes: Vec<Note>,
}

struct Note {
    category: &'static str,
    text: String,
}

pub struct ActiveHistory {
    key: &'static str,
    prefix: usize,
    overhead: usize,
    input_limit: Option<u32>,
    exchanges: Vec<Exchange>,
    checkpoint: Vec<Note>,
    progress: Progress,
    raw: usize,
    estimated: usize,
    counted: usize,
    ceiling: usize,
    last_cap: Option<(usize, usize)>,
    trace: bool,
    policy: (bool, Option<u32>),
}

impl ActiveHistory {
    pub fn new(body: &Value, key: &'static str) -> Self {
        let prefix = body[key].as_array().expect("provider history").len();
        let overhead = body
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k != key)
            .map(|(_, v)| tokens(v) + 4)
            .sum();
        Self {
            key,
            prefix,
            overhead,
            input_limit: None,
            exchanges: vec![],
            checkpoint: vec![],
            progress: Progress::default(),
            raw: overhead,
            estimated: overhead,
            counted: 0,
            ceiling: 0,
            last_cap: None,
            policy: (true, None),
            trace: std::env::var_os("EIRENE_HARNESS_DIAGNOSTICS").is_some_and(|s| s == "1"),
        }
    }

    pub fn set_policy(&mut self, config: Option<&crate::config::Config>) {
        if let Some(config) = config {
            self.policy = config.compaction_policy();
        }
    }

    pub fn set_input_limit(&mut self, limit: Option<u32>) {
        self.input_limit = limit;
    }
    pub fn reset_reply_cap(&mut self) {
        self.last_cap = None;
    }

    pub fn begin_exchange(&mut self, body: &Value) {
        self.progress.begin_exchange();
        self.exchanges.push(Exchange {
            start: body[self.key].as_array().unwrap().len(),
            notes: vec![],
        });
    }

    pub fn steer_user(&mut self, body: &mut Value, cancel: Option<&Cancellation>) {
        let Some(cancel) = cancel else { return };
        for text in cancel.take_steering() {
            let rows = body[self.key].as_array_mut().unwrap();
            let field = if self.key == "contents" {
                "parts"
            } else {
                "content"
            };
            if rows.len() > self.counted
                && let Some(last) = rows.last_mut().filter(|row| row["role"] == "user")
                && let Some(parts) = last[field].as_array_mut()
            {
                parts.push(match self.key {
                    "contents" => json!({"text":text}),
                    "input" => json!({"type":"input_text","text":text}),
                    _ => json!({"type":"text","text":text}),
                });
            } else if self.key == "contents" {
                rows.push(json!({"role":"user","parts":[{"text":text}]}));
            } else {
                rows.push(json!({"role":"user","content":text}));
            }
            if self.exchanges.is_empty() {
                self.prefix = rows.len();
            } else {
                self.exchanges.last_mut().unwrap().notes.push(Note {
                    category: "User correction",
                    text,
                });
            }
            self.progress = Progress::default();
        }
    }

    pub fn remember_progress(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.note("Decisions and remaining work", clipped(text.trim(), 768));
        }
    }

    fn note(&mut self, category: &'static str, text: String) {
        if let Some(exchange) = self.exchanges.last_mut() {
            exchange.notes.push(Note { category, text });
        }
    }

    pub fn record(&mut self, name: &str, args: &Value, result: &mut ToolResult) {
        let range = self.progress.observe(name, args, result);
        let target = args["path"]
            .as_str()
            .or_else(|| args["command"].as_str())
            .or_else(|| args["question"].as_str())
            .unwrap_or_default();
        let query = args["pattern"]
            .as_str()
            .map(|s| format!(" matching {}", clipped(s, 100)))
            .unwrap_or_default();
        let category = match name {
            "ask_user" if !result.error => "User clarification",
            _ if result.error => "Failed attempts",
            "write" | "edit" | "apply_patch" | "edit_files" | "write_file" | "edit_file" => {
                "Changes"
            }
            "shell" | "run_command" | "read_image" | "browser_screenshot" | "browser_interact" => {
                "Checks and command results"
            }
            "plan" | "update_goal" => "Decisions and remaining work",
            _ => "Inspected",
        };
        let excerpt = if category == "Inspected" {
            128
        } else if category == "User clarification" {
            result.output.len()
        } else {
            384
        };
        let text = format!(
            "{name} {}{range}{query} — {}",
            clipped(target, 192),
            clipped(result.output.trim(), excerpt)
        );
        self.note(category, text);
    }

    fn measure(&mut self, body: &Value, measured: Option<usize>) -> usize {
        let rows = body[self.key].as_array().unwrap();
        let delta = rows[self.counted..].iter().map(tokens).sum::<usize>();
        self.estimated = measured.unwrap_or(self.estimated).saturating_add(delta);
        self.raw += delta;
        self.counted = rows.len();
        self.estimated
    }

    fn recount(&mut self, body: &Value) {
        let rows = body[self.key].as_array().unwrap();
        let raw = self.overhead + rows.iter().map(tokens).sum::<usize>();
        // Keep the last provider calibration even across a response without
        // usage. A rewrite removes a fraction of the raw request, not the
        // same absolute number of tokens in both tokenizers.
        self.estimated =
            ((self.estimated as u128 * raw as u128).div_ceil(self.raw.max(1) as u128)) as usize;
        self.raw = raw;
        self.counted = rows.len();
    }

    pub fn prepare(&mut self, body: &mut Value, window: u32, usage: &mut Usage) -> io::Result<()> {
        self.progress.check()?;
        let measured = (!usage.context_estimated && usage.context_tokens > 0 && self.counted > 0)
            .then_some(usage.context_tokens as usize);
        let mut estimate = self.measure(body, measured);
        let field = REPLY_FIELDS
            .iter()
            .find(|f| body.pointer(f).is_some())
            .copied();
        let mut requested = field
            .and_then(|f| body.pointer(f)?.as_u64())
            .map(|n| n as usize);
        if let Some((original, fitted)) = self.last_cap.take()
            && requested == Some(fitted)
        {
            requested = Some(original);
        }
        let window = window as usize;
        self.ceiling = ceiling(window, self.input_limit, requested, self.policy);
        let before = estimate;
        let mut reason = if usage.requests == 0 {
            "initial"
        } else {
            "append"
        };
        if estimate >= self.ceiling && self.counted > self.prefix {
            let target = self.ceiling * 3 / 4;
            if self.reduce(body, estimate, target, false) {
                reason = "context_pressure";
                estimate = self.estimated;
                usage.compactions += 1;
            }
        }
        // Only lower an existing supported field. Never send new unsupported
        // settings to a subscription endpoint or increase a user token budget.
        if let (Some(key), Some(original)) = (field, requested) {
            // The fallback estimator can overcount a chat template. A
            // one-token reply would guarantee repeated truncation even
            // when the provider could still fit a useful answer.
            let minimum = if measured.is_none() {
                (window / 20).clamp(1, 512)
            } else {
                1
            };
            let fitted = original.min(
                window
                    .saturating_sub(estimate.saturating_add(window / 50))
                    .max(minimum),
            );
            if fitted < original {
                self.last_cap = Some((original, fitted));
            }
            *body.pointer_mut(key).unwrap() = json!(fitted);
        }
        usage.context_window = window as u32;
        usage.input_limit = self.input_limit;
        usage.context_budget = Some(self.ceiling as u32);
        usage.context_tokens = estimate as u64;
        usage.context_estimated = true;
        if self.trace {
            eprintln!(
                "{}",
                json!({"event":"eirene.request","request":usage.requests+1,"window":window,
                "estimated_input":estimate,"prior_to_pruning":before,"budget":self.ceiling,
                "prefix":reason,"compactions":usage.compactions})
            );
        }
        Ok(())
    }

    pub fn report(&self, usage: &Usage) {
        if self.trace {
            eprintln!(
                "{}",
                json!({"event":"eirene.response","input":usage.input_tokens,
                "cache_write_tokens":usage.cache_write_tokens,
                "cached":usage.cache_reported.then_some(usage.cached_input_tokens),
                "uncached":usage.cache_reported.then_some(usage.input_tokens.saturating_sub(usage.cached_input_tokens)),
                "output":usage.output_tokens,"reasoning":usage.reasoning_tokens,"truncated":usage.truncated})
            );
        }
    }

    pub fn recover_overflow(&mut self, body: &mut Value, usage: &mut Usage) -> bool {
        self.measure(body, None);
        let before = self.estimated;
        let mut changed = self.reduce(body, before, before / 2, true);
        if changed {
            usage.compactions = usage.compactions.saturating_add(1);
        }
        // Initial prompts have no tool outputs to prune. Some providers
        // reject input + requested reply, even for an otherwise valid
        // prompt. Preserve the request and retry with less output reserve.
        if !changed
            && let Some(cap) = REPLY_FIELDS
                .iter()
                .find_map(|path| body.pointer(path)?.as_u64().map(|n| (*path, n)))
            && cap.1 > 512
        {
            *body.pointer_mut(cap.0).unwrap() = json!((cap.1 / 2).max(512));
            self.last_cap = None;
            changed = true;
        }
        if self.trace {
            eprintln!(
                "{}",
                json!({"event":"eirene.overflow","before":before,"after":self.estimated,"retry":changed})
            );
        }
        changed
    }

    fn reduce(&mut self, body: &mut Value, estimate: usize, target: usize, force: bool) -> bool {
        let original = self.raw;
        let raw_target = ((target as u128 * original as u128) / estimate.max(1) as u128) as usize;
        let mut remaining = original.saturating_sub(raw_target);
        let Some(latest) = self.exchanges.last().map(|exchange| exchange.start) else {
            return false;
        };
        let rows = body[self.key].as_array_mut().unwrap();
        // Keep the newest complete exchange intact unless it alone overflows.
        for row in &mut rows[self.prefix..latest] {
            prune_outputs(row, &mut remaining, 384);
            if remaining == 0 {
                break;
            }
        }
        if remaining > 0 {
            self.checkpoint_before_tail(rows, remaining, raw_target);
        }
        self.recount(body);
        if self.estimated > self.ceiling || force && self.estimated > target {
            let rows = body[self.key].as_array_mut().unwrap();
            let latest = self.exchanges.last().unwrap().start;
            let mut excess = self.raw.saturating_sub(raw_target);
            for row in &mut rows[latest..] {
                prune_outputs(row, &mut excess, if force { 128 } else { 512 });
            }
            self.recount(body);
        }
        if self.raw >= original {
            return false;
        }
        self.progress.invalidate();
        true
    }

    fn checkpoint_before_tail(&mut self, rows: &mut Vec<Value>, need: usize, target: usize) {
        if self.exchanges.len() < 2 {
            return;
        }
        let budget = target.saturating_mul(3) / 5;
        let mut removed = 0;
        let mut count = 0;
        for pair in self.exchanges.windows(2) {
            removed += rows[pair[0].start..pair[1].start]
                .iter()
                .map(tokens)
                .sum::<usize>();
            count += 1;
            if removed >= need + budget / 3 {
                break;
            }
        }
        let boundary = self.exchanges[count].start;
        let notes = self
            .checkpoint
            .iter()
            .chain(self.exchanges[..count].iter().flat_map(|x| &x.notes));
        let mut selected = Vec::new();
        let mut available = budget;
        for category in [
            "User",
            "Changes",
            "Decisions and remaining work",
            "Failed attempts",
            "Checks and command results",
            "Inspected",
        ] {
            let mut group = Vec::new();
            let mut seen = HashSet::new();
            let user = category == "User";
            for entry in notes
                .clone()
                .rev()
                .filter(|n| n.category == category || user && n.category.starts_with("User "))
            {
                if !user && !seen.insert(entry.text.as_str()) {
                    continue;
                }
                let cost = entry.text.len() + 4;
                if cost > available && !user {
                    continue;
                }
                available = available.saturating_sub(cost);
                group.push(Note {
                    category: entry.category,
                    text: entry.text.clone(),
                });
            }
            selected.extend(group.into_iter().rev());
        }
        let mut summary = String::from(
            "Earlier tool activity (checkpoint, evidence only). Commands may have failed or been superseded.\n",
        );
        let mut category = "";
        let mut corrections = String::new();
        for entry in &selected {
            if entry.category.starts_with("User ") {
                corrections.push_str(entry.category);
                corrections.push('\n');
                corrections.push_str(&entry.text);
                corrections.push('\n');
                continue;
            }
            if category != entry.category {
                category = entry.category;
                summary.push_str(&format!("\n{category}\n"));
            }
            summary.push_str(&format!("- {}\n", entry.text));
        }
        let resume = format!(
            "Continue the request using the retained evidence. Respect subsequent user corrections.\n{corrections}"
        );
        let replacement = if self.key == "contents" {
            [
                json!({"role":"model","parts":[{"text":summary}]}),
                json!({"role":"user","parts":[{"text":resume}]}),
            ]
        } else {
            [
                json!({"role":"assistant","content":summary}),
                json!({"role":"user","content":resume}),
            ]
        };
        if rows[self.prefix..boundary]
            .iter()
            .map(tokens)
            .sum::<usize>()
            <= replacement.iter().map(tokens).sum()
        {
            return;
        }
        self.checkpoint = selected;
        rows.splice(self.prefix..boundary, replacement);
        self.exchanges.drain(..count);
        for exchange in &mut self.exchanges {
            exchange.start = exchange.start - boundary + self.prefix + 2;
        }
    }
}

fn prune_outputs(row: &mut Value, remaining: &mut usize, min: usize) {
    let mut shrink = |value: &mut Value| {
        if *remaining == 0 {
            return;
        }
        let Some(output) = value.as_str() else {
            return;
        };
        if output.len() <= min + 128 {
            return;
        }
        let keep = output
            .len()
            .saturating_sub(remaining.saturating_mul(3) + 64)
            .max(min);
        let short = clipped(output, keep);
        if short.len() < output.len() {
            *remaining = remaining.saturating_sub((output.len() - short.len()) / 3);
            *value = Value::String(short);
        }
    };
    if row["role"] == "tool" {
        shrink(&mut row["content"]);
    } else if row["type"] == "function_call_output" {
        shrink(&mut row["output"]);
    } else if row["role"] == "user" {
        for field in ["parts", "content"] {
            if let Some(parts) = row.get_mut(field).and_then(Value::as_array_mut) {
                for part in parts {
                    if part["type"] == "tool_result" {
                        shrink(&mut part["content"]);
                    } else if let Some(output) =
                        part.pointer_mut("/functionResponse/response/output")
                    {
                        shrink(output);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn append(history: &mut ActiveHistory, body: &mut Value, i: usize, len: usize) {
        history.begin_exchange(body);
        let id = format!("c{i}");
        let mut result = ToolResult {
            output: format!("evidence-{i} {} end-{i}", "x".repeat(len)),
            error: false,
            image: None,
        };
        let name = if i == 0 { "edit" } else { "read" };
        history.record(name, &json!({"path":format!("source-{i}")}), &mut result);
        let rows = body[history.key].as_array_mut().unwrap();
        let data = result.output;
        rows.extend(match history.key {
            "input"=>[json!({"type":"function_call","call_id":id,"name":name}),json!({"type":"function_call_output","call_id":id,"output":data})],
            "contents"=>[json!({"role":"model","parts":[{"functionCall":{"id":id,"name":name},"thoughtSignature":"signed"}]}),json!({"role":"user","parts":[{"functionResponse":{"id":id,"response":{"output":data}}}]})],
            _ if body_is_anthropic(rows)=>[json!({"role":"assistant","content":[{"type":"thinking","signature":"signed"},{"type":"tool_use","id":id,"name":name}]}),json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":data}]})],
            _=>[json!({"role":"assistant","tool_calls":[{"id":id}],"reasoning_content":"signed"}),json!({"role":"tool","tool_call_id":id,"content":data})]
        });
    }
    fn body_is_anthropic(rows: &[Value]) -> bool {
        rows[0]["content"] == "anthropic"
    }
    fn initial(key: &'static str, text: &str) -> (ActiveHistory, Value, Usage) {
        let body = json!({"tools":[{"name":"read"}],(key):[{"role":"user","content":text}]});
        (ActiveHistory::new(&body, key), body, Usage::default())
    }
    #[test]
    fn large_windows_retain_exact_prefixes_without_round_thresholds() {
        for key in ["messages", "input", "contents"] {
            let (mut h, mut body, mut usage) = initial(key, "original task");
            h.prepare(&mut body, 1_048_576, &mut usage).unwrap();
            for i in 0..160 {
                append(&mut h, &mut body, i, 7200);
                h.prepare(&mut body, 1_048_576, &mut usage).unwrap();
            }
            assert_eq!(usage.compactions, 0);
            assert_eq!(body[key].as_array().unwrap().len(), 321);
            assert!(body[key][2].to_string().contains(&"x".repeat(7200)));
        }
    }

    #[test]
    fn every_protocol_preserves_the_request_and_pairs_under_pressure() {
        for (key, request) in [
            ("input", "task"),
            ("contents", "task"),
            ("messages", "task"),
            ("messages", "anthropic"),
        ] {
            let (mut h, mut body, mut usage) = initial(key, request);
            for i in 0..120 {
                append(&mut h, &mut body, i, 2000);
                h.prepare(&mut body, 8192, &mut usage).unwrap();
                let rows = body[key].as_array().unwrap();
                assert_eq!(rows[0]["content"], request);
                assert!(
                    rows.last()
                        .unwrap()
                        .to_string()
                        .contains(&format!("end-{i}"))
                );
                assert!(
                    body.to_string().contains("source-0")
                        || rows[2].to_string().contains("evidence-0")
                );
                for pair in rows[1..].chunks(2) {
                    assert_eq!(pair.len(), 2);
                    if pair[0].to_string().contains("Earlier tool activity") {
                        continue;
                    }
                    let (left, right) = match key {
                        "input" => (&pair[0]["call_id"], &pair[1]["call_id"]),
                        "contents" => (
                            &pair[0]["parts"][0]["functionCall"]["id"],
                            &pair[1]["parts"][0]["functionResponse"]["id"],
                        ),
                        _ if request == "anthropic" => (
                            &pair[0]["content"][1]["id"],
                            &pair[1]["content"][0]["tool_use_id"],
                        ),
                        _ => (&pair[0]["tool_calls"][0]["id"], &pair[1]["tool_call_id"]),
                    };
                    assert!(left.is_string());
                    assert_eq!(left, right);
                }
            }
            assert!(usage.compactions > 0 && usage.compactions < 100);
            assert!(usage.context_tokens < 8192);
        }
    }

    #[test]
    fn budget_uses_last_reported_input_not_cumulative_usage() {
        let (mut h, mut body, mut usage) = initial("messages", "task");
        h.prepare(&mut body, 65536, &mut usage).unwrap();
        usage.input_tokens = 9_000_000;
        usage.context_tokens = 12_000;
        usage.context_estimated = false;
        append(&mut h, &mut body, 1, 3000);
        h.prepare(&mut body, 65536, &mut usage).unwrap();
        assert!((13_000..13_200).contains(&usage.context_tokens));
        assert_eq!(usage.compactions, 0);
        assert!(tokens(&json!({"type":"image","source":{"data":"x".repeat(500_000)}})) < 5000);
        assert_eq!(
            ceiling(1_048_576, Some(50_000), Some(8192), (true, None)),
            50_000
        );
        assert_eq!(ceiling(1_048_576, None, None, (true, Some(12_000))), 12_000);
    }

    #[test]
    fn missing_usage_preserves_calibration_and_smaller_user_caps() {
        let (mut h, mut body, mut usage) = initial("messages", "goal");
        body["max_tokens"] = json!(4096);
        h.prepare(&mut body, 64000, &mut usage).unwrap();
        usage.context_estimated = false;
        usage.context_tokens = 15000;
        append(&mut h, &mut body, 1, 1000);
        h.prepare(&mut body, 64000, &mut usage).unwrap();
        let calibrated = usage.context_tokens;
        append(&mut h, &mut body, 2, 1000);
        h.prepare(&mut body, 64000, &mut usage).unwrap();
        assert!(usage.context_tokens > calibrated && calibrated > 15000);
        h.reset_reply_cap();
        body["max_tokens"] = json!(42);
        h.prepare(&mut body, 64000, &mut usage).unwrap();
        assert_eq!(body["max_tokens"], 42);
    }

    #[test]
    fn first_overflow_can_reduce_reply_without_rewriting_the_request() {
        let (mut h, mut body, mut usage) = initial("messages", "original");
        body["max_tokens"] = json!(4096);
        h.prepare(&mut body, 64000, &mut usage).unwrap();
        assert!(h.recover_overflow(&mut body, &mut usage));
        h.prepare(&mut body, 64000, &mut usage).unwrap();
        assert_eq!(body["max_tokens"], 2048);
        assert_eq!(usage.compactions, 0);
        assert_eq!(body["messages"][0]["content"], "original");
    }

    #[test]
    fn force_shrinks_one_huge_result_without_losing_call_ids() {
        let (mut h, mut body, mut usage) = initial("messages", "original");
        append(&mut h, &mut body, 1, 100_000);
        h.prepare(&mut body, 1_000_000, &mut usage).unwrap();
        assert!(h.recover_overflow(&mut body, &mut usage));
        assert_eq!(body["messages"][2]["tool_call_id"], "c1");
        assert!(body["messages"][2]["content"].as_str().unwrap().len() < 75000);
    }

    #[test]
    #[cfg(unix)]
    fn correction_survives_repeated_compaction_and_does_not_change_prefix() {
        let (mut h, mut body, mut usage) = initial("messages", "original");
        append(&mut h, &mut body, 0, 500);
        let cancel = Cancellation::default();
        cancel.steer("Use the updated specification".into());
        h.steer_user(&mut body, Some(&cancel));
        for n in 1..160 {
            append(&mut h, &mut body, n, 700);
            h.prepare(&mut body, 8192, &mut usage).unwrap();
        }
        assert_eq!(body["messages"][0]["content"], "original");
        assert_eq!(
            body.to_string()
                .matches("Use the updated specification")
                .count(),
            1
        );
    }
}
