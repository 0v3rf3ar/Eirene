//! A fixed-height usage overview. Lay it out from counters, never by wrapping
//! the CLI report. A separate detail view retains exact counts and long lists.
use super::{sessions, token_count, usage_spans, wrap_notice};
use crate::terminal_cells::{cells, fit, pair};
use std::ops::Range;

type Line = (String, Vec<Range<usize>>);

pub(super) struct Panel {
    pub usage: sessions::SessionUsage,
    pub baseline: sessions::SessionUsage,
    pub pricing: Option<crate::config::Config>,
    pub estimated_output: bool,
    pub model: String,
    pub provider: String,
    pub turns: u64,
    pub elapsed: String,
    pub running: bool,
    pub resumed: bool,
    pub limits: Vec<String>,
    pub rates: Vec<String>,
    pub account: Option<(&'static str, Vec<String>)>,
    pub page: usize,
}

fn metric(value: Option<u64>) -> String {
    value.map_or_else(|| "—".into(), token_count)
}

fn dollars(value: Option<f64>) -> String {
    match value {
        Some(0.0) => "$0.00".into(),
        Some(n) if n < 0.000001 => "<$0.000001".into(),
        Some(n) if n < 1.0 => format!("${n:.6}"),
        Some(n) => format!("${n:.2}"),
        None => "—".into(),
    }
}

fn meter(width: usize, name: &str, amount: &str, percent: Option<f64>) -> String {
    let Some(percent) = percent else {
        return pair(name, amount, width);
    };
    let pct = format!("{percent:.2}%");
    let values = format!("{amount}  {pct:>7}");
    if cells(&values) + cells(name) + 2 > width {
        return pair(name, &pct, width);
    }
    let bars = width.saturating_sub(13 + cells(&values).max(28));
    if bars < 5 {
        return pair(name, &values, width);
    }
    let fill = ((percent.clamp(0.0, 100.0) / 100.0) * bars as f64).round() as usize;
    let bar = format!("{}{}", "━".repeat(fill), "┄".repeat(bars - fill));
    pair(&format!("{name:<11}{bar}"), &values, width)
}

fn grid(width: usize, fields: &[(&str, String)], cols: usize) -> Vec<String> {
    let gap = if width >= 56 { 3 } else { 2 };
    let col = (width - gap * (cols - 1)) / cols;
    fields
        .chunks(cols)
        .map(|row| {
            row.iter()
                .enumerate()
                .map(|(i, (key, value))| {
                    let size = if i + 1 == cols {
                        width - (col + gap) * i
                    } else {
                        col
                    };
                    pair(key, value, size)
                })
                .collect::<Vec<_>>()
                .join(&" ".repeat(gap))
        })
        .collect()
}

fn heading(title: &str, hint: &str, width: usize) -> String {
    let space = width.saturating_sub(5);
    if cells(title) + cells(hint) + 2 <= space {
        pair(title, hint, space)
    } else {
        fit(title, space)
    }
}

fn account_rows(width: usize, rows: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    let mut index = 0;
    while let Some(left) = rows.get(index) {
        if let Some(right) = rows.get(index + 1)
            && cells(left) + cells(right) + 3 <= width
        {
            result.push(pair(left, right, width));
            index += 2;
        } else {
            result.push(fit(left, width));
            index += 1;
        }
    }
    result
}

impl Panel {
    // Replace the current turn on each repaint. Progress events are cumulative,
    // and the on-disk session can already contain the turn before Finished.
    pub fn refresh(&mut self, active: Option<&serde_json::Value>, extra: u64, seconds: u64) {
        self.running = true;
        self.elapsed = sessions::elapsed_label(seconds);
        self.estimated_output = extra > 0;
        self.usage.clone_from(&self.baseline);
        if active.is_none() && extra == 0 {
            return;
        }
        let mut record = active.cloned().unwrap_or_else(|| serde_json::json!({}));
        if extra > 0 {
            let count = record["output_tokens"].as_u64().unwrap_or_default();
            record["output_tokens"] = count.saturating_add(extra).into();
            record["output_reported"] = true.into();
            record["provider_total_tokens"] = serde_json::Value::Null;
            record["cost_usd"] = serde_json::Value::Null;
        }
        let model = record["model"].as_str().unwrap_or(&self.model);
        self.usage.include_turn(model, &record);
        self.turns = self.usage.totals.recorded_turns as u64;
        if let Some(config) = &self.pricing {
            self.usage.estimate_cost(config);
        }
    }

    fn output_count(&self) -> String {
        let count = self.usage.totals.output_tokens;
        if self.estimated_output {
            format!("~{count}")
        } else {
            count.to_string()
        }
    }

    fn total_count(&self) -> String {
        let t = &self.usage.totals;
        if self.estimated_output || (self.running && t.missing_counts) {
            format!("~{}", t.displayed_total())
        } else {
            t.displayed_total().to_string()
        }
    }

    fn detail_rows(&self, width: usize) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some((title, rows)) = &self.account {
            lines.push((*title).to_owned());
            lines.extend_from_slice(rows);
        }
        lines.extend_from_slice(&self.limits);
        if !self.usage.id.is_empty() {
            lines.push(format!("Session {}", self.usage.id));
        }
        if self.resumed {
            lines.push("Session totals include earlier turns.".into());
        }
        let totals = &self.usage.totals;
        lines.push(format!(
            "Input {}  ·  Output {}  ·  Total {}",
            totals.displayed_input(),
            self.output_count(),
            self.total_count()
        ));
        lines.push(format!("Raw input {}", totals.input_tokens));
        if !totals.missing_cache || totals.cached_input_tokens > 0 {
            lines.push(format!(
                "Cached input {}{}",
                if totals.missing_cache { "≥" } else { "" },
                totals.cached_input_tokens
            ));
        }
        if let Some(n) = self.usage.context_tokens {
            lines.push(format!("Restored transcript ~{n} tokens"));
        }
        if let Some(cost) = self.usage.cost_usd {
            let label = if self.usage.estimated_usd.is_some() {
                "Estimated"
            } else {
                "Reported"
            };
            lines.push(format!("{label} session cost ${cost:.8}"));
        } else if let Some(cost) = self.usage.reported_usd {
            lines.push(format!(
                "Reported subtotal ${cost:.8} · other rates missing"
            ));
        }
        lines.extend(self.usage.details(self.running));
        if !self.usage.by_model.is_empty() {
            lines.push("Models".into());
            for (name, t) in &self.usage.by_model {
                lines.push(format!(
                    "{}  {} in · {} out",
                    crate::plain(name),
                    t.displayed_input(),
                    t.output_tokens
                ));
            }
        }
        lines.extend_from_slice(&self.rates);
        lines
            .iter()
            .flat_map(|line| wrap_notice(line, width))
            .collect()
    }

    pub fn advance(&mut self, width: u16, height: u16, back: bool) {
        let (w, h) = Self::size(width, height);
        let pages = 1 + self.detail_rows(w).len().div_ceil(h - 1);
        self.page = if back {
            (self.page + pages - 1) % pages
        } else {
            (self.page + 1) % pages
        };
    }

    pub fn size(width: u16, height: u16) -> (usize, usize) {
        let w = usize::from(width.saturating_sub(4)).clamp(1, 68);
        let h = usize::from(height.saturating_sub(2)).clamp(2, 20);
        (w, h)
    }

    pub fn layout(&self, width: u16, height: u16) -> Vec<Line> {
        let (w, h) = Self::size(width, height);
        let rows = if self.page == 0 {
            self.overview(w, h)
        } else {
            let details = self.detail_rows(w);
            let pages = details.len().div_ceil(h - 1).max(1);
            let page = self.page.min(pages);
            let title = if pages == 1 {
                "Usage details".into()
            } else {
                format!("Details {page}/{pages}")
            };
            let mut rows = vec![heading(
                &title,
                if page < pages {
                    "Tab next"
                } else {
                    "Tab overview"
                },
                w,
            )];
            rows.extend(details.into_iter().skip((page - 1) * (h - 1)).take(h - 1));
            rows
        };
        rows.into_iter()
            .enumerate()
            .map(|(index, line)| {
                let line = fit(&line, w);
                let spans = if index == 0 {
                    let end = line.find("Tab ").unwrap_or(line.len());
                    std::iter::once(0..line[..end].trim_end().len()).collect()
                } else if self.page == 0 && index == 1 && !self.model.is_empty() {
                    let name = fit(&self.model, w.saturating_sub(cells(&self.provider) + 1));
                    if !name.is_empty() && line.starts_with(&name) {
                        std::iter::once(0..name.len()).collect()
                    } else {
                        vec![]
                    }
                } else {
                    let mut spans = usage_spans(&line);
                    if let Some(start) = line.find('━') {
                        let end = start
                            + line[start..]
                                .chars()
                                .take_while(|c| *c == '━')
                                .map(char::len_utf8)
                                .sum::<usize>();
                        spans.push(start..end);
                        spans.sort_by_key(|r| r.start);
                    }
                    spans
                };
                (line, spans)
            })
            .collect()
    }

    fn overview(&self, w: usize, h: usize) -> Vec<String> {
        let u = &self.usage;
        let t = &u.totals;
        let mut title = "Usage".to_string();
        if self.running {
            title.push_str(" · In progress");
        }
        if self.resumed && w >= 60 {
            title.push_str(" · Resumed");
        }
        let turns = format!(
            "{} turn{}",
            self.turns,
            if self.turns == 1 { "" } else { "s" }
        );
        for part in [&turns, &self.elapsed] {
            if cells(&title) + cells(part) + 21 <= w {
                title.push_str(" · ");
                title.push_str(part);
            }
        }
        let mut rows = vec![heading(
            &title,
            if w >= 35 { "Tab details" } else { "Tab" },
            w,
        )];
        let model = pair(&self.model, &self.provider, w);
        if h >= 6 && !model.is_empty() {
            rows.push(model);
        }
        if t.recorded_turns == 0 {
            rows.push("nothing sent yet".into());
        } else {
            let narrow = w < 58;
            let tiny = w < 40;
            let cols = if narrow { 2 } else { 3 };
            let incurred = if u.cost_usd.is_none() && u.reported_usd.is_some() {
                "Subtotal"
            } else if u.estimated_usd.is_some() {
                "Est. cost"
            } else if narrow {
                "Cost"
            } else {
                "Session cost"
            };
            let turn = match (self.running, u.last_turn_estimated) {
                (true, true) => "Turn est.",
                (true, false) => "This turn",
                (false, true) => "Last est.",
                (false, false) => "Last turn",
            };
            let costs = if tiny {
                pair(incurred, &dollars(u.cost_usd.or(u.reported_usd)), w)
            } else {
                grid(
                    w,
                    &[
                        (incurred, dollars(u.cost_usd.or(u.reported_usd))),
                        (turn, dollars(u.last_turn_cost_usd)),
                    ],
                    2,
                )
                .remove(0)
            };
            let context = match (u.last_input_tokens, u.context_window) {
                (Some(n), Some(limit)) => format!(
                    "{}{} / {}",
                    if u.context_estimated { "~" } else { "" },
                    token_count(n),
                    token_count(limit)
                ),
                (Some(n), None) => token_count(n),
                (None, _) => u
                    .context_tokens
                    .map_or_else(|| "—".into(), |n| format!("~{} restored", token_count(n))),
            };
            let cached = if u.uncached_input_tokens.is_some() {
                format!(
                    "{} / {}",
                    token_count(t.cached_input_tokens),
                    token_count(t.input_tokens)
                )
            } else if t.cached_input_tokens > 0 {
                format!("≥{}", token_count(t.cached_input_tokens))
            } else {
                "—".into()
            };
            let context = meter(w, "Context", &context, u.context_percent);
            let cache = meter(w, "Cache hit", &cached, u.cache_hit_percent);
            let input = metric((t.turns_with_input_count > 0).then_some(t.displayed_input()));
            let output = if self.running && t.turns_with_output_count > 0 {
                self.output_count()
            } else {
                metric((t.turns_with_output_count > 0).then_some(t.output_tokens))
            };
            let total = if self.running && t.turns_with_output_count > 0 {
                self.total_count()
            } else if t.missing_counts {
                "—".into()
            } else {
                token_count(t.displayed_total())
            };
            let fields = [
                (if tiny { "In" } else { "Input" }, input),
                (if tiny { "Out" } else { "Output" }, output),
                ("Total", total),
                (
                    if tiny { "Raw" } else { "Raw input" },
                    metric((t.turns_with_input_count > 0).then_some(t.input_tokens)),
                ),
                (
                    if tiny { "Reason" } else { "Reasoning" },
                    metric(u.reasoning_tokens),
                ),
                (
                    if w >= 65 { "Cache writes" } else { "Writes" },
                    metric(u.cache_write_tokens),
                ),
                (
                    if tiny { "Req" } else { "Requests" },
                    metric(u.request_count),
                ),
                ("Tools", token_count(u.tool_call_count)),
                ("Retries", metric(u.retry_count)),
                ("Budget", metric(u.context_budget)),
                (
                    if narrow { "Compacts" } else { "Compactions" },
                    metric(u.compaction_count_complete.then_some(u.compaction_count)),
                ),
                (
                    "Run time",
                    sessions::elapsed_label(u.elapsed_seconds.round() as u64),
                ),
            ];
            let table = grid(w, &fields, cols);
            let space = h.saturating_sub(rows.len() + 1);
            let airy = space >= table.len() + 5;
            if airy {
                rows.push("─".repeat(w));
            }
            if space >= 2 {
                rows.push(context);
            }
            if space >= 3 {
                rows.push(cache);
            }
            if airy {
                rows.push(String::new());
            }
            let room = h.saturating_sub(rows.len() + 1 + usize::from(airy));
            rows.extend(table.into_iter().take(room));
            if airy {
                rows.push("─".repeat(w));
            }
            rows.push(costs);
        }
        if let Some((name, account)) = &self.account
            && rows.len() + 2 <= h
        {
            rows.push(pair(
                name,
                &"─".repeat(w.saturating_sub(cells(name) + 1)),
                w,
            ));
            rows.extend(account_rows(w, account).into_iter().take(h - rows.len()));
        }
        if !self.limits.is_empty() && rows.len() + 2 <= h {
            rows.extend(self.limits.iter().take(h - rows.len()).map(|r| fit(r, w)));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::super::{KeyCode, Palette, ReferencePopup};
    use super::*;

    fn sample() -> Panel {
        let mut usage = sessions::SessionUsage::default();
        usage.include_turn(
            "org/Model-35B",
            &serde_json::json!({
                "input_tokens":5960375,"output_tokens":31483,"cached_input_tokens":5595008,
                "cache_write_tokens":0,"reasoning_tokens":17426,"request_count":91,
                "tool_call_count":164,"retry_count":2,"compaction_count":1,"seconds":645.5,
                "context_tokens":42614,"context_window":262144,"context_budget":222822,
                "cost_usd":0.050040924
            }),
        );
        usage.estimate_cost(&crate::config::Config::default());
        Panel {
            baseline: usage.clone(),
            pricing: None,
            estimated_output: false,
            usage,
            model: "org/Model-35B".into(),
            provider: "Hugging Face · high".into(),
            turns: 5,
            elapsed: "18m 15s".into(),
            running: false,
            resumed: false,
            limits: vec![],
            rates: vec![],
            account: None,
            page: 0,
        }
    }

    #[test]
    fn live_counts_replace_estimates_and_keep_the_selected_page() {
        let mut panel = sample();
        panel.page = 1;
        let record =
            serde_json::json!({"input_tokens":10,"output_tokens":5,"cached_input_tokens":2});
        panel.refresh(Some(&record), 3, 10);
        assert_eq!(panel.output_count(), "~31491");
        panel.refresh(Some(&record), 4, 11);
        assert_eq!(panel.output_count(), "~31492");
        panel.refresh(Some(&record), 0, 12);
        assert_eq!(panel.output_count(), "31488");
        assert_eq!(panel.usage.totals.recorded_turns, 2);
        assert_eq!(panel.page, 1);
        assert!(
            panel
                .overview(80, 20)
                .iter()
                .any(|row| row.contains("31488"))
        );
        assert!(
            panel
                .detail_rows(80)
                .iter()
                .any(|row| row.contains("Output 31488"))
        );
    }

    #[test]
    fn overview_fits_one_screen_and_details_keep_exact_counts() {
        let mut panel = sample();
        for (w, h) in [(80, 24), (54, 16), (40, 12), (32, 10)] {
            let lines = panel.layout(w, h);
            assert!(lines.len() + 2 <= usize::from(h));
            assert!(
                lines
                    .iter()
                    .any(|(s, spans)| s.contains("$0.050041") && !spans.is_empty())
            );
            for key in ["5.96M", "31.48k", "365.37k", "93.87%", "16.26%"] {
                assert!(
                    lines.iter().any(|(line, _)| line.contains(key)),
                    "missing {key} at {w}x{h}"
                );
            }
        }
        let text = panel.overview(68, 20).join("\n");
        for key in [
            "5.96M",
            "31.48k",
            "365.37k",
            "93.87%",
            "16.26%",
            "$0.050041",
            "Compactions",
            "Budget",
            "Tools",
        ] {
            assert!(text.contains(key), "{key}");
        }
        panel.advance(80, 24, false);
        assert!(
            panel
                .layout(80, 24)
                .iter()
                .any(|(line, _)| line.contains("5960375"))
        );
        panel.advance(80, 24, true);
        assert_eq!(panel.page, 0);
    }

    #[test]
    fn usage_never_scrolls_and_keeps_each_span_inside_its_row() {
        let _locale = crate::terminal_cells::Utf8Locale::enter().unwrap();
        let mut panel = sample();
        panel.model = "测试/🚀 long model ".repeat(9);
        panel.account = Some((
            "DeepSeek account",
            vec!["Available balance · 1,234.50 USD".into(); 20],
        ));
        panel.limits = vec!["API limits · 10s ago".into(), "Example".repeat(16)];
        let mut popup = ReferencePopup {
            heatmap: None,
            help: None,
            usage: Some(Box::new(panel)),
            sandbox: None,
            process: None,
            memory: None,
            status: None,
            title: "Usage".into(),
            body: String::new(),
            offset: 0,
            position: None,
            drag: None,
        };
        for w in [8, 18, 24, 32, 40, 44, 55, 61, 62, 70, 72, 80, 132] {
            for h in [6, 8, 10, 12, 15, 16, 19, 24, 40] {
                assert!(!popup.overflows(w, h));
                popup.scroll(KeyCode::Down, w, h);
                assert_eq!(popup.offset, 0);
                for page in [0, 1, 7] {
                    popup.usage.as_mut().unwrap().page = page;
                    let overlay = popup.overlay(w, h, Palette::named("dracula"));
                    assert!(overlay.scrollbar.is_none());
                    assert!(
                        overlay.width <= w
                            && overlay.top as usize + overlay.body.len() + 2 <= h as usize
                    );
                    for (line, spans) in overlay.body.iter().zip(&overlay.bold) {
                        assert!(cells(line) + 4 <= overlay.width as usize, "{line}");
                        let mut cursor = 0;
                        for span in spans {
                            assert!(span.start >= cursor && line.get(span.clone()).is_some());
                            cursor = span.end;
                        }
                    }
                }
            }
        }
    }
}
