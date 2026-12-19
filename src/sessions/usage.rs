//! Saved turn counters are additive. A missing provider breakdown must remain
//! distinguishable from a reported zero, even across legacy session records.
use super::{field, prompt_history, read_session, replay_export_record, session_path};
use crate::{config::Config, providers::Usage};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader},
    path::Path,
};

fn percentage(n: u64, max: u64) -> Option<f64> {
    (max != 0).then(|| 100.0 * n as f64 / max as f64)
}

pub(crate) fn counters(usage: &Usage) -> Value {
    let cache = usage.input_reported && usage.cache_reported;
    json!({
        "input_tokens":usage.input_tokens, "output_tokens":usage.output_tokens,
        "input_reported":usage.input_reported, "output_reported":usage.output_reported,
        "cached_input_tokens":usage.cached_input_tokens, "cache_reported":usage.cache_reported,
        "uncached_input_tokens":cache.then(||usage.input_tokens.saturating_sub(usage.cached_input_tokens)),
        "cache_hit_percent":cache.then(||percentage(usage.cached_input_tokens,usage.input_tokens)).flatten(),
        "cache_write_tokens":usage.cache_write_tokens, "reasoning_tokens":usage.reasoning_tokens,
        "provider_total_tokens":usage.total_tokens, "request_count":usage.requests, "retry_count":usage.retries,
        "tool_call_count":usage.tool_calls, "compaction_count":usage.compactions,
        "context_tokens":usage.context_tokens,"context_window":usage.context_window,
        "input_limit":usage.input_limit,"context_budget":usage.context_budget,
        "context_percent":percentage(usage.context_tokens,usage.context_window as u64),
        "context_estimated":usage.context_estimated,"invalid_tool_calls":usage.invalid_tool_calls,
        "cost_usd":usage.cost_usd,
    })
}

#[derive(Clone, Default, Serialize)]
pub struct TokenTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub recorded_turns: usize,
    pub turns_with_input_count: usize,
    pub turns_with_output_count: usize,
    #[serde(skip)]
    pub(crate) written: u64,
    #[serde(skip)]
    pub(crate) missing_counts: bool,
    #[serde(skip)]
    pub(crate) missing_cache: bool,
}

impl TokenTotals {
    pub fn displayed_input(&self) -> u64 {
        self.input_tokens.saturating_sub(self.cached_input_tokens)
    }
    pub fn displayed_total(&self) -> u64 {
        self.displayed_input().saturating_add(self.output_tokens)
    }
    fn add(&mut self, record: &Value, auxiliary: bool) {
        let input = record["input_tokens"].as_u64();
        let output = record["output_tokens"].as_u64();
        let complete_input = input.is_some() && record["input_reported"] != false;
        let complete_output = output.is_some() && record["output_reported"] != false;
        self.missing_counts |= !complete_input || !complete_output;
        self.missing_cache |= !complete_input
            || !record["cached_input_tokens"].is_u64()
            || record["cache_reported"] == false;
        if !auxiliary {
            self.recorded_turns += 1;
            self.turns_with_input_count += usize::from(complete_input);
            self.turns_with_output_count += usize::from(complete_output);
        }
        let input = input.unwrap_or(0);
        let cached = record["cached_input_tokens"]
            .as_u64()
            .unwrap_or(0)
            .min(input);
        let written = record["cache_write_tokens"]
            .as_u64()
            .unwrap_or(0)
            .min(input - cached);
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output.unwrap_or(0));
        self.cached_input_tokens = self.cached_input_tokens.saturating_add(cached);
        self.written = self.written.saturating_add(written);
    }

    fn price(&self, config: &Config, model: &str) -> Option<f64> {
        if self.missing_counts {
            return None;
        }
        config.model_cost(
            model,
            self.input_tokens,
            self.output_tokens,
            (!self.missing_cache).then_some(self.cached_input_tokens),
            self.written,
        )
    }
}

#[derive(Clone, Default, Serialize)]
pub struct SessionUsage {
    pub id: String,
    #[serde(flatten)]
    pub totals: TokenTotals,
    pub background: BTreeMap<String, TokenTotals>,
    pub by_model: BTreeMap<String, TokenTotals>,
    pub cost_usd: Option<f64>,
    pub reported_usd: Option<f64>,
    pub estimated_usd: Option<f64>,
    pub cost_source: Option<&'static str>,
    #[serde(skip)]
    pub unpriced: BTreeMap<String, TokenTotals>,
    #[serde(skip)]
    pub huggingface: BTreeMap<String, TokenTotals>,
    /// Estimate for the next turn's restored transcript, excluding system/tools.
    #[serde(rename = "restored_context_tokens")]
    pub(crate) context_tokens: Option<u64>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub last_input_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub input_limit: Option<u64>,
    pub context_budget: Option<u64>,
    pub context_estimated: bool,
    pub context_percent: Option<f64>,
    pub uncached_input_tokens: Option<u64>,
    pub cache_hit_percent: Option<f64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub provider_total_tokens: Option<u64>,
    pub request_count: Option<u64>,
    pub retry_count: Option<u64>,
    pub invalid_tool_calls: Option<u64>,
    pub tool_call_count: u64,
    pub compaction_count: u64,
    pub compaction_count_complete: bool,
    pub elapsed_seconds: f64,
    pub last_turn_cost_usd: Option<f64>,
    pub last_turn_estimated: bool,
    #[serde(skip)]
    last_turn: Option<TokenTotals>,
    #[serde(skip)]
    meters: usize,
}

impl SessionUsage {
    #[cfg(unix)]
    pub fn include_turn(&mut self, model: &str, record: &Value) {
        self.meter(model, record, false, 0);
    }

    fn meter(&mut self, model: &str, record: &Value, auxiliary: bool, tools: u64) {
        let first = self.meters == 0;
        self.meters += 1;
        let sum = |total: Option<u64>, key: &str| {
            let n = record[key].as_u64()?;
            Some(if first { n } else { total?.saturating_add(n) })
        };
        self.cache_write_tokens = sum(self.cache_write_tokens, "cache_write_tokens");
        self.reasoning_tokens = sum(self.reasoning_tokens, "reasoning_tokens");
        self.provider_total_tokens = sum(self.provider_total_tokens, "provider_total_tokens");
        self.request_count = sum(self.request_count, "request_count");
        self.retry_count = sum(self.retry_count, "retry_count");
        self.invalid_tool_calls = sum(self.invalid_tool_calls, "invalid_tool_calls");
        self.tool_call_count = self
            .tool_call_count
            .saturating_add(record["tool_call_count"].as_u64().unwrap_or(tools));
        let compactions = record["compaction_count"].as_u64();
        self.compaction_count_complete =
            (first || self.compaction_count_complete) && compactions.is_some();
        self.compaction_count = self
            .compaction_count
            .saturating_add(compactions.unwrap_or(0));
        self.elapsed_seconds += record["seconds"].as_f64().unwrap_or(0.0).max(0.0);
        let cost = record["cost_usd"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0);
        if !auxiliary {
            self.last_turn_cost_usd = cost;
            self.last_turn_estimated = false;
            self.last_turn = cost.is_none().then(|| {
                let mut last = TokenTotals::default();
                last.add(record, false);
                last
            });
            self.model = Some(model.into());
            if let Some(provider) = record["provider"].as_str() {
                self.provider = Some(provider.into());
            }
            let positive = |field: &str| record[field].as_u64().filter(|n| *n > 0);
            self.last_input_tokens = positive("context_tokens");
            self.context_window = positive("context_window");
            self.input_limit = positive("input_limit");
            self.context_budget = positive("context_budget");
            self.context_estimated = record["context_estimated"] == true;
            self.context_percent = self
                .last_input_tokens
                .zip(self.context_window)
                .and_then(|(n, max)| percentage(n, max));
        }
        if let Some(cost) = cost {
            *self.reported_usd.get_or_insert(0.0) += cost;
        } else {
            self.unpriced
                .entry(model.to_owned())
                .or_default()
                .add(record, auxiliary);
            if self.provider.as_deref() == Some("huggingface")
                && !auxiliary
                && record["input_reported"] != false
                && record["output_reported"] != false
            {
                self.huggingface
                    .entry(model.to_owned())
                    .or_default()
                    .add(record, false);
            }
        }
        self.totals.add(record, auxiliary);
        self.by_model
            .entry(model.to_owned())
            .or_default()
            .add(record, auxiliary);
        let total = self.totals.input_tokens;
        let hits = self.totals.cached_input_tokens;
        self.uncached_input_tokens = (!self.totals.missing_cache).then_some(total - hits);
        self.cache_hit_percent = self
            .uncached_input_tokens
            .and_then(|_| percentage(hits, total));
    }

    pub fn details(&self, running: bool) -> Vec<String> {
        let number = |n: Option<u64>| n.map_or_else(|| "n/a".to_owned(), |n| n.to_string());
        let mut rows = Vec::new();
        for (kind, t) in &self.background {
            rows.push(format!(
                "Background {kind} ×{} · {} in · {} out",
                t.recorded_turns,
                t.displayed_input(),
                t.output_tokens
            ));
        }
        if self.totals.missing_cache {
            rows.push("Input and total exclude only known cache hits.".into());
        }
        let which = if running { "Current" } else { "Last" };
        if let Some(n) = self.last_input_tokens {
            let percent = self
                .context_percent
                .map_or(String::new(), |p| format!(" ({p:.2}%)"));
            rows.push(format!(
                "{which} request context {}{n} / {}{percent}",
                if self.context_estimated { "~" } else { "" },
                number(self.context_window)
            ));
            if let Some(budget) = self.context_budget {
                rows.push(format!(
                    "Prompt budget {budget} · Input limit {}",
                    number(self.input_limit.or(self.context_window))
                ));
            }
        } else {
            rows.push(format!("{which} request context unavailable"));
        }
        rows.push(format!(
            "Requests {} · Retries {} · Tools {}",
            number(self.request_count),
            number(self.retry_count),
            self.tool_call_count
        ));
        let count = match (self.compaction_count_complete, self.compaction_count) {
            (false, 0) => "n/a".into(),
            (false, n) => format!("at least {n}"),
            (true, n) => n.to_string(),
        };
        rows.push(format!(
            "Compactions {count} · Turn time {:.1}s",
            self.elapsed_seconds
        ));
        rows.push(format!(
            "Uncached input {} · Cache writes {}",
            number(self.uncached_input_tokens),
            number(self.cache_write_tokens)
        ));
        rows.push(format!(
            "Reasoning within output {} · Provider total {}",
            number(self.reasoning_tokens),
            number(self.provider_total_tokens)
        ));
        if let Some(percent) = self.cache_hit_percent {
            rows.push(format!("Cache hit rate {percent:.2}%"));
        } else {
            rows.push("Cache hit rate unavailable".into());
        }
        if self.totals.missing_counts {
            rows.push("Some request token counts are unavailable.".into());
        }
        rows.push(self.last_turn_cost_usd.map_or_else(
            || format!("{which} turn cost unavailable"),
            |cost| {
                format!(
                    "{which} turn {} ${cost:.8}",
                    if self.last_turn_estimated {
                        "estimate"
                    } else {
                        "reported"
                    }
                )
            },
        ));
        if let (Some(reported), Some(estimated)) = (self.reported_usd, self.estimated_usd) {
            rows.push(format!(
                "Reported ${reported:.8} + estimated ${estimated:.8}"
            ));
        }
        rows
    }

    pub fn summary(&self) -> Vec<String> {
        let total = self.totals.displayed_total();
        let mut lines = vec![
            format!("Input tokens: {}", self.totals.displayed_input()),
            format!("Output tokens: {}", self.totals.output_tokens),
            format!("Total tokens: {total}"),
        ];
        if let Some(tokens) = self.context_tokens {
            lines.push(format!("Restored transcript estimate {tokens} tokens"));
        }
        if let Some(share) = self.cache_hit_percent {
            let share = format!("{share:.2}");
            lines.push(format!(
                "Cached input: {} ({}%)",
                self.totals.cached_input_tokens,
                share.trim_end_matches('0').trim_end_matches('.')
            ));
        } else if self.totals.missing_cache {
            lines.push(format!(
                "Cached input unavailable · {} known",
                self.totals.cached_input_tokens
            ));
        }
        if let Some(cost) = self.cost_usd {
            let label = if self.unpriced.is_empty() {
                "Reported cost"
            } else {
                "Estimated cost"
            };
            lines.push(format!("{label}: ${cost:.8}"));
        } else if let Some(subtotal) = self.reported_usd {
            lines.push(format!(
                "Reported subtotal ${subtotal:.8} · session cost unavailable"
            ));
        } else {
            lines.push("Session cost unavailable".into());
        }
        if let Some(model) = &self.model {
            lines.push(format!(
                "Last model {} / {model}",
                self.provider.as_deref().unwrap_or("unknown")
            ));
        }
        lines.extend(self.details(false));
        lines.extend(self.by_model.iter().map(|(model, totals)| {
            format!(
                "{model}  {} in  {} out",
                totals.displayed_input(),
                totals.output_tokens
            )
        }));
        lines
    }

    pub fn estimate_cost(&mut self, config: &Config) {
        if let (Some(last), Some(model)) = (&self.last_turn, &self.model) {
            self.last_turn_cost_usd = last.price(config, model);
            self.last_turn_estimated = self.last_turn_cost_usd.is_some();
        }
        self.estimated_usd = if self.unpriced.is_empty() {
            None
        } else {
            self.unpriced.iter().try_fold(0.0, |sum, (model, totals)| {
                let sum = sum + totals.price(config, model)?;
                sum.is_finite().then_some(sum)
            })
        };
        self.cost_usd = if self.unpriced.is_empty() {
            self.reported_usd
        } else {
            self.estimated_usd
                .map(|n| n + self.reported_usd.unwrap_or(0.0))
        };
        self.cost_source = self
            .cost_usd
            .map(|_| match (self.reported_usd, self.estimated_usd) {
                (Some(_), Some(_)) => "mixed",
                (_, Some(_)) => "estimated",
                _ => "reported",
            });
    }
}

pub fn usage(directory: &Path, id: &str, include_context: bool) -> io::Result<SessionUsage> {
    let path = session_path(directory, id)?;
    let mut usage = SessionUsage {
        id: id.to_owned(),
        ..Default::default()
    };
    let mut model = String::new();
    let mut messages = Vec::new();
    let mut tools = 0u64;
    read_session(id, BufReader::new(File::open(path)?), |record| {
        if include_context {
            replay_export_record(&mut messages, record);
        }
        match field(record, "t") {
            "background_usage" => {
                usage
                    .background
                    .entry(field(record, "kind").into())
                    .or_default()
                    .add(record, false);
                usage.meter(field(record, "model"), record, true, 0);
            }
            "compact" => {
                usage.compaction_count = usage.compaction_count.saturating_add(1);
                if record["usage"].is_object() {
                    usage.meter(field(record, "model"), &record["usage"], true, 0);
                }
                usage.last_input_tokens = None;
                usage.context_percent = None;
            }
            "tool_result" | "provider_tool" => tools += 1,
            "user" => model.clear(),
            "headless" | "assistant" if !field(record, "model").is_empty() => {
                model = field(record, "model").to_owned();
                usage.provider = record["provider"].as_str().map(str::to_owned);
            }
            "turn_status" => {
                let name = record["model"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!model.is_empty()).then_some(model.as_str()))
                    .unwrap_or("unknown");
                usage.meter(name, record, false, tools);
                tools = 0;
            }
            _ => {}
        }
    })?
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "saved session has no metadata"))?;
    usage.tool_call_count = usage.tool_call_count.saturating_add(tools);
    usage.context_tokens = include_context.then(|| estimate_context(&messages));
    Ok(usage)
}

fn estimate_context(messages: &[Value]) -> u64 {
    prompt_history(messages)
        .iter()
        .map(|message| (message.content.len().div_ceil(3) + 8) as u64)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_turns_keep_inclusive_totals_and_exact_provider_cost() {
        let mut usage = SessionUsage::default();
        for input in [1_000u64, 5_000] {
            let turn = Usage {
                input_tokens: input,
                output_tokens: 500,
                cached_input_tokens: input - 250,
                cache_write_tokens: Some(100),
                cache_reported: true,
                input_reported: true,
                output_reported: true,
                reasoning_tokens: Some(400),
                context_window: 10_000,
                context_tokens: input,
                context_budget: Some(8500),
                total_tokens: Some(input + 500),
                requests: 2,
                tool_calls: 3,
                retries: 1,
                cost_usd: Some(0.0000000123),
                ..Default::default()
            };
            usage.meter("m", &counters(&turn), false, 3);
        }
        usage.estimate_cost(&Config::default());
        let json = serde_json::to_value(&usage).unwrap();
        assert_eq!(json["provider_total_tokens"], 7000);
        assert_eq!(json["reasoning_tokens"], 800);
        assert_eq!(json["cache_write_tokens"], 200);
        assert_eq!(json["uncached_input_tokens"], 500);
        assert_eq!(json["context_percent"], 50.0);
        assert_eq!(json["last_input_tokens"], 5000);
        assert_eq!(json["request_count"], 4);
        assert_eq!(json["tool_call_count"], 6);
        assert_eq!(json["cost_source"], "reported");
        assert_eq!(json["cost_usd"], 0.0000000246);
        assert!(json.get("cache_write_input_tokens").is_none());
    }
    #[test]
    fn a_missing_breakdown_stays_unknown_in_a_mixed_session() {
        let mut usage = SessionUsage::default();
        let legacy = json!({"input_tokens":100, "output_tokens":10,"cost_usd":0.0});
        usage.meter("legacy", &legacy, false, 3);
        let turn = Usage {
            input_tokens: 100,
            output_tokens: 20,
            cached_input_tokens: 50,
            requests: 2,
            cost_usd: Some(0.01),
            input_reported: true,
            output_reported: true,
            cache_reported: true,
            reasoning_tokens: Some(5),
            ..Default::default()
        };
        usage.meter("modern", &counters(&turn), false, 0);
        usage.estimate_cost(&Config::default());
        assert_eq!(usage.cost_usd, Some(0.01));
        assert_eq!(usage.request_count, None);
        assert_eq!(usage.uncached_input_tokens, None);
        assert_eq!(usage.cache_hit_percent, None);
        assert_eq!(usage.reasoning_tokens, None);
        assert!(!usage.compaction_count_complete);
        assert_eq!(usage.tool_call_count, 3);
        assert_eq!(usage.totals.input_tokens, 200);
        assert_eq!(usage.totals.cached_input_tokens, 50);
        assert!(!usage.summary().join("\n").contains("25%"));
    }
    #[test]
    fn manual_compaction_adds_charges_without_inventing_user_turns() {
        let mut usage = SessionUsage::default();
        let record = json!({"input_tokens":120,"cached_input_tokens":0,"output_tokens":8,"cost_usd":0.25,"request_count":1});
        usage.meter("model", &record, false, 1);
        usage.meter("model", &record, true, 0);
        usage.estimate_cost(&Config::default());
        assert_eq!(usage.totals.recorded_turns, 1);
        assert_eq!(usage.request_count, Some(2));
        assert_eq!(usage.cache_hit_percent, Some(0.0));
        assert_eq!(usage.cost_usd, Some(0.5));
        assert_eq!(usage.last_turn_cost_usd, Some(0.25));
    }
}

#[cfg(all(unix, test))]
#[test]
fn background_usage_survives_reload_without_changing_the_last_turn() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("test.jsonl"),br#"{"t":"meta","sandbox":"/work","name":"Fixture"}
{"t":"turn_status","model":"main","input_tokens":20000,"cached_input_tokens":18000,"output_tokens":500,"request_count":1,"context_tokens":20000}
"#).unwrap();
    let before = usage(&dir, "test", false).unwrap();
    assert_eq!(before.totals.displayed_total(), 2500);
    assert_eq!(before.cache_hit_percent, Some(90.0));
    let meter = Usage {
        input_tokens: 100,
        output_tokens: 10,
        cached_input_tokens: 20,
        requests: 1,
        input_reported: true,
        output_reported: true,
        cache_reported: true,
        ..Default::default()
    };
    for kind in ["title", "recap", "prompt-suggest"] {
        let record = crate::after_turn::meter(kind, "helper", &meter);
        super::save_background(&dir, "test", &record).unwrap();
    }
    let saved = usage(&dir, "test", false).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(saved.totals.recorded_turns, 1);
    assert_eq!(saved.request_count, Some(4));
    assert_eq!(saved.last_input_tokens, Some(20000));
    assert_eq!(saved.model.as_deref(), Some("main"));
    assert_eq!(saved.background["title"].displayed_total(), 90);
    assert_eq!(saved.totals.input_tokens, 20300);
    assert_eq!(saved.totals.displayed_total(), 2770);
    assert!(saved.summary().contains(&"Total tokens: 2770".to_string()));
}
