use crate::{
    aside_markup::{Line as Markup, Style},
    local_time, sessions,
    terminal_cells::{cells, fit, pair},
    tui_theme::{Palette, readable, rgb},
};
use crossterm::style::{Attribute, Color};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, SystemTime},
};

type Counts = BTreeMap<String, usize>;
type Line = (String, Vec<(std::ops::Range<usize>, Ink)>);
#[derive(Clone, Copy)]
enum Ink {
    Heading,
    Label,
    Value,
    Rule,
    Heat(usize),
}
use Ink::*;

const SCALE: [char; 5] = ['·', '░', '▒', '▓', '█'];

fn styled(text: String, ink: Ink) -> Line {
    let len = text.len();
    (text, vec![(0..len, ink)])
}

fn metric(label: &str, value: &str, width: usize) -> Line {
    let value = fit(value, width.saturating_sub(3));
    let text = pair(label, &value, width);
    let end = text.len();
    let start = text.strip_suffix(&value).map_or(end, str::len);
    (text, vec![(0..start, Label), (start..end, Value)])
}

fn grid_row(text: String) -> Line {
    let mut spans = Vec::new();
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if let Some(level) = SCALE.iter().position(|&glyph| glyph == c) {
            if start < i {
                spans.push((start..i, Label));
            }
            start = i + c.len_utf8();
            spans.push((i..start, Heat(level)));
        }
    }
    if start < text.len() {
        spans.push((start..text.len(), Label));
    }
    (text, spans)
}

fn paint((mut text, spans): Line, palette: Palette) -> Markup {
    // Default inherits the terminal background but still supports color.
    let native = palette.background == Color::Reset;
    let plain = native && palette.reply_accent() == Color::Reset;
    let (heading, label, value, scale) = if palette.light_background() {
        (
            0x6741ad,
            0x40526b,
            0x994900,
            [0xd6e0e5, 0xa1e5ab, 0x52bc69, 0x23883e, 0x0b5423],
        )
    } else {
        (
            0xc5afff,
            0xb3c2d9,
            0xffcf83,
            [0x485569, 0x21703a, 0x2da44e, 0x50d56a, 0x9bffa9],
        )
    };
    let mut result = Markup::default();
    for (range, ink) in spans {
        if range.is_empty() {
            continue;
        }
        let bold = matches!(ink, Heading | Value);
        let color = match ink {
            _ if plain || (native && !matches!(ink, Heat(_))) => Color::Reset,
            Heading => readable(rgb(heading), palette.background),
            Label => readable(rgb(label), palette.background),
            Value => readable(rgb(value), palette.background),
            Rule => rgb(scale[0]),
            Heat(i) => {
                // Keep UTF-8 byte offsets stable when replacing density glyphs.
                if i > 0 && crate::terminal_cells::width('■') == 1 {
                    text.replace_range(range.clone(), "■");
                }
                rgb(scale[i])
            }
        };
        let mut attributes = vec![Attribute::NormalIntensity];
        if bold {
            attributes.push(Attribute::Bold);
        }
        result.spans.push((
            range,
            Style {
                foreground: Some(color),
                attributes,
                ..Style::default()
            },
        ));
    }
    result.text = text;
    result
}

#[derive(Default)]
pub(super) struct Activity {
    days: BTreeMap<i64, u64>,
    models: Counts,
    artifacts: Option<usize>,
    tools: Counts,
    turns: usize,
    chats: usize,
    tokens: u64,
    undated: u64,
    malformed: usize,
    longest: f64,
    fast: usize,
    settings: usize,
    skipped: usize,
}

// Use calendar days so a daylight saving transition cannot break a streak.
fn jan1(year: i64) -> i64 {
    let y = year - 1;
    365 * y + y / 4 - y / 100 + y / 400
}

fn ordinal(tm: &libc::tm) -> i64 {
    jan1(i64::from(tm.tm_year) + 1900) + i64::from(tm.tm_yday)
}

fn top(counts: &Counts) -> Option<(&str, usize)> {
    counts
        .iter()
        .max_by_key(|(_, n)| *n)
        .map(|(name, n)| (name.as_str(), *n))
}

fn share(n: usize, total: usize) -> String {
    format!("{:.0}% ({n}/{total})", 100.0 * n as f64 / total as f64)
}

fn name(record: &serde_json::Value, key: &str) -> Option<String> {
    record[key]
        .as_str()
        .map(crate::plain)
        .filter(|s| !s.is_empty())
}

impl Activity {
    fn load(directory: &Path) -> io::Result<Self> {
        let mut data = Self {
            artifacts: crate::artifacts::list(None, "").ok().map(|rows| rows.len()),
            ..Self::default()
        };
        for (_, path) in sessions::session_files(directory)? {
            if File::open(path)
                .and_then(|f| data.scan(BufReader::new(f)))
                .is_err()
            {
                data.skipped += 1;
            }
        }
        Ok(data)
    }

    fn scan(&mut self, mut reader: impl BufRead) -> io::Result<()> {
        let mut line = Vec::new();
        let mut elapsed = 0.0;
        let mut model = None;
        let mut summary = sessions::SessionSummary::default();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(row) = serde_json::from_slice::<serde_json::Value>(&line) else {
                self.malformed += 1;
                continue;
            };
            sessions::visit_summary(&mut summary, &row);
            let usage = match row["t"].as_str() {
                Some("turn_status" | "background_usage") => Some(&row),
                Some("compact") if row["usage"].is_object() => Some(&row["usage"]),
                _ => None,
            };
            if let Some(record) = usage {
                let mut totals = sessions::TokenTotals::default();
                totals.add(record, row["t"] != "turn_status");
                let tokens = totals.displayed_total();
                self.tokens = self.tokens.saturating_add(tokens);
                if let Some(ts) = row["ts"]
                    .as_f64()
                    .or_else(|| record["ts"].as_f64())
                    .filter(|t| *t > 0.0)
                    && let Ok(d) = Duration::try_from_secs_f64(ts)
                    && let Some(time) = SystemTime::UNIX_EPOCH.checked_add(d)
                    && let Ok(tm) = local_time::local_time(time)
                {
                    let day = self.days.entry(ordinal(&tm)).or_default();
                    *day = day.saturating_add(tokens);
                } else {
                    self.undated = self.undated.saturating_add(tokens);
                }
            }
            match row["t"].as_str().unwrap_or_default() {
                "user" => model = None,
                "assistant" | "headless" => model = name(&row, "model"),
                "tool_result" | "provider_tool" => {
                    if let Some(tool) = name(&row, "name") {
                        *self.tools.entry(tool).or_default() += 1;
                    }
                }
                "turn_status" => {
                    elapsed += row["seconds"].as_f64().unwrap_or_default().max(0.0);
                    if let Some(model) = name(&row, "model").or(model.take()) {
                        *self.models.entry(model).or_default() += 1;
                    }
                    if let Some(enabled) = row["fast_mode"].as_bool() {
                        self.settings += 1;
                        self.fast += usize::from(enabled);
                    }
                }
                _ => {}
            }
        }
        if let Some(session) = summary.finish("") {
            self.turns += session.turns;
            self.chats += 1;
            self.longest = self.longest.max(elapsed);
        }
        Ok(())
    }

    fn streaks(&self, today: i64) -> (usize, usize) {
        let mut last = None;
        let (mut current, mut best) = (0, 0);
        for &day in self.days.range(..=today).map(|(d, _)| d) {
            current = if last == Some(day - 1) {
                current + 1
            } else {
                1
            };
            best = best.max(current);
            last = Some(day);
        }
        if last < Some(today - 1) {
            current = 0;
        }
        (current, best)
    }

    fn calendar(&self, tm: &libc::tm, width: usize) -> Vec<String> {
        let today = ordinal(tm);
        let sunday = today - i64::from(tm.tm_wday);
        let start = sunday - 52 * 7;
        let peak = self
            .days
            .range(start..=today)
            .map(|(_, n)| *n)
            .max()
            .unwrap_or_default();
        let step = if width >= 109 { 2 } else { 1 };
        let cols = ((width.saturating_sub(3)) / step).clamp(1, 53);
        let mut rows = Vec::new();
        let year = i64::from(tm.tm_year) + 1900;
        for first in (0..53).step_by(cols) {
            let end = (first + cols).min(53);
            let mut months = "   ".to_string();
            for y in year - 1..=year {
                let mut day = jan1(y);
                let feb = if jan1(y + 1) - day == 366 { 29 } else { 28 };
                for (month, len) in [
                    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
                    "Dec",
                ]
                .into_iter()
                .zip([31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31])
                {
                    if (start..=today).contains(&day) {
                        let col = ((day - start) / 7) as usize;
                        if (first..end).contains(&col) {
                            let pos = 3 + (col - first) * step;
                            if pos >= months.len() && pos + 3 <= width {
                                months.push_str(&" ".repeat(pos - months.len()));
                                months.push_str(month);
                            }
                        }
                    }
                    day += len;
                }
            }
            rows.push(months);
            for (i, label) in ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
                .iter()
                .enumerate()
            {
                let mut row = format!("{label} ");
                for col in first..end {
                    let day = start + col as i64 * 7 + i as i64;
                    if day > today {
                        break;
                    }
                    let glyph = match self.days.get(&day) {
                        None => '·',
                        Some(&n) if n == 0 || peak == 0 => '░',
                        Some(&n) => {
                            SCALE[1..][(((n as f64 / peak as f64).sqrt() * 4.0) as usize).min(3)]
                        }
                    };
                    row.push(glyph);
                    if step == 2 {
                        row.push(' ');
                    }
                }
                rows.push(row);
            }
        }
        rows
    }

    fn layout(&self, tm: &libc::tm, w: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        let date = format!(
            "{:04}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        );
        lines.push(styled(
            pair("Token activity  /  53 weeks", &date, w.saturating_sub(5)),
            Heading,
        ));
        lines.push(styled("─".repeat(w), Rule));
        if self.chats == 0 {
            lines.push(styled(fit("No saved turns yet.", w), Label));
        } else {
            let (current, best) = self.streaks(ordinal(tm));
            let peak = self.days.values().copied().max().unwrap_or_default();
            let secs = self.longest as u64;
            let fields = [
                ("Lifetime", super::token_count(self.tokens)),
                ("Peak day", super::token_count(peak)),
                (
                    "Longest chat",
                    if secs < 60 {
                        format!("{secs}s")
                    } else if secs < 3600 {
                        format!("{}m {}s", secs / 60, secs % 60)
                    } else {
                        format!("{}h {}m", secs / 3600, secs / 60 % 60)
                    },
                ),
                ("Streak", format!("{current}d")),
                ("Best streak", format!("{best}d")),
            ];
            let cols = (w / 14).clamp(1, 5);
            for group in fields.chunks(cols) {
                let size = w / cols;
                for ink in [Value, Label] {
                    let text: String = group
                        .iter()
                        .map(|(k, v)| {
                            let item = if matches!(ink, Value) { v.as_str() } else { k };
                            format!("{item:^size$}")
                        })
                        .collect();
                    lines.push(styled(fit(&text, w), ink));
                }
            }
            lines.push(Line::default());
            lines.extend(
                self.calendar(tm, w)
                    .into_iter()
                    .map(|row| grid_row(fit(&row, w))),
            );
            lines.push(grid_row(pair(
                "Less · ░ ▒ ▓ █ More",
                "Uncached input + output",
                w,
            )));
            lines.push(styled("─".repeat(w), Rule));
            let split = w >= 84 && !self.tools.is_empty();
            let left = if split { w * 3 / 5 } else { w };
            let right = if split { w - left - 4 } else { w };
            let mut insights = vec![styled(fit("Activity insights", left), Heading)];
            if let Some((model, n)) = top(&self.models) {
                insights.push(metric("Top model", model, left));
                insights.push(metric(
                    "Share (model recorded)",
                    &share(n, self.models.values().sum()),
                    left,
                ));
            }
            if self.undated > 0 {
                insights.push(metric("Undated tokens", &self.undated.to_string(), left));
            }
            let count = self.artifacts.map(|n| n.to_string());
            insights.push(metric(
                "Artifacts",
                count.as_deref().unwrap_or("Unavailable"),
                left,
            ));
            if self.settings > 0 {
                insights.push(metric(
                    "Fast mode enabled",
                    &share(self.fast, self.settings),
                    left,
                ));
            }
            if self.settings == 0 {
                insights.push(metric("Fast mode", "Unrecorded", left));
            }
            for (name, n) in [
                ("Chats", self.chats),
                ("Turns", self.turns),
                ("Active days", self.days.len()),
            ] {
                insights.push(metric(name, &n.to_string(), left));
            }
            let mut tools: Vec<_> = self.tools.iter().collect();
            tools.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
            let mut ranked = Vec::new();
            if !tools.is_empty() {
                ranked.push(styled(fit("Most used tools", right), Heading));
            }
            for (tool, n) in tools.into_iter().take(5) {
                ranked.push(metric(tool, &n.to_string(), right));
            }
            if split {
                insights.resize_with(insights.len().max(ranked.len()), Line::default);
                ranked.resize_with(insights.len(), Line::default);
                for ((text, spans), (tool, styles)) in insights.iter_mut().zip(ranked) {
                    text.push_str(&" ".repeat(left + 2 - cells(text)));
                    spans.push((text.len()..text.len() + "│".len(), Rule));
                    text.push_str("│ ");
                    let offset = text.len();
                    text.push_str(&tool);
                    spans.extend(
                        styles
                            .into_iter()
                            .map(|(r, ink)| (r.start + offset..r.end + offset, ink)),
                    );
                }
            } else {
                if !ranked.is_empty() {
                    insights.push(Line::default());
                }
                insights.extend(ranked);
            }
            lines.extend(insights);
        }
        if self.malformed > 0 {
            lines.push(styled(
                fit(&format!("{} unreadable records", self.malformed), w),
                Label,
            ));
        }
        if self.skipped > 0 {
            lines.push(styled(
                fit(&format!("{} unreadable files", self.skipped), w),
                Label,
            ));
        }
        lines
    }
}

pub(super) enum Panel {
    Loading(mpsc::Receiver<io::Result<Activity>>),
    Ready(Activity, libc::tm),
    Error(String),
}

impl Panel {
    pub(super) fn web_view(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Loading(_) => json!({"title":"Activity","pending":true}),
            Self::Error(error) => json!({"title":"Activity","notice":error}),
            Self::Ready(data, tm) => {
                let today = ordinal(tm);
                let days = (today - 83..=today)
                    .map(|day| data.days.get(&day).copied().unwrap_or_default())
                    .collect::<Vec<_>>();
                json!({"title":"Activity","fields":{"Sessions":data.chats,"Turns":data.turns,"Tokens":data.tokens,"Artifacts":data.artifacts},"days":days})
            }
        }
    }

    pub fn open(directory: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(Activity::load(&directory));
        });
        Self::Loading(rx)
    }
    pub fn poll(&mut self) -> bool {
        let Self::Loading(rx) = self else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(e) => Err(io::Error::other(e)),
        };
        *self = match result.and_then(|data| Ok((data, local_time::local_time(SystemTime::now())?)))
        {
            Ok((data, tm)) => Self::Ready(data, tm),
            Err(e) => Self::Error(crate::plain(&e.to_string())),
        };
        true
    }
    pub fn height(&self, w: usize) -> usize {
        self.layout(w).len()
    }
    pub fn render(&self, w: usize, palette: Palette) -> Vec<Markup> {
        self.layout(w)
            .into_iter()
            .map(|line| paint(line, palette))
            .collect()
    }
    fn layout(&self, w: usize) -> Vec<Line> {
        match self {
            Self::Loading(_) => vec![(fit("Reading saved activity…", w), vec![])],
            Self::Error(e) => vec![(fit(e, w), vec![])],
            Self::Ready(data, tm) => data.layout(tm, w),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_uses_progressive_greens_on_light_and_dark_backgrounds() {
        for (background, light) in [(0x171b26, false), (0xfafafa, true)] {
            let mut palette = Palette::named("solitude");
            palette.background = rgb(background);
            let grid = paint(grid_row("░▒▓█".into()), palette);
            let mut previous = if light { 255 } else { 0 };
            for (_, style) in grid.spans {
                let Some(Color::Rgb { r, g, b }) = style.foreground else {
                    panic!("expected RGB")
                };
                assert!(g > r && g > b);
                assert!(if light { g < previous } else { g > previous });
                previous = g;
            }
        }
    }

    #[test]
    fn scale_matches_legend_and_values_stand_out() {
        let mut palette = Palette::named("solitude");
        for background in [rgb(0x171b26), rgb(0xfafafa)] {
            palette.background = background;
            let grid = paint(grid_row("·░▒▓█".into()), palette);
            let legend = paint(grid_row("Less · ░ ▒ ▓ █ More".into()), palette);
            assert_eq!(grid.spans.len(), 5);
            for (index, (_, style)) in grid.spans.iter().enumerate() {
                assert!(
                    grid.spans[..index]
                        .iter()
                        .all(|(_, prev)| prev.foreground != style.foreground)
                );
                assert_eq!(legend.spans[2 * index + 1].1.foreground, style.foreground);
            }
            let metric = paint(metric("Top model", "model α", 40), palette);
            assert_ne!(metric.spans[0].1.foreground, metric.spans[1].1.foreground);
            assert_eq!(&metric.text[metric.spans[1].0.clone()], "model α");
        }
    }

    #[test]
    fn default_uses_colored_squares_and_falls_back_to_density_without_color() {
        let mut palette = crate::tui_theme::THEMES
            .iter()
            .find(|theme| theme.0 == "default")
            .unwrap()
            .2;
        let grid = paint(grid_row("·░▒▓█".into()), palette);
        let legend = paint(grid_row("Less · ░ ▒ ▓ █ More".into()), palette);
        assert_eq!(grid.text, "·■■■■");
        assert_eq!(legend.text, "Less · ■ ■ ■ ■ More");
        for (i, (_, style)) in grid.spans.iter().enumerate() {
            assert_ne!(style.foreground, Some(Color::Reset));
            assert_eq!(style.foreground, legend.spans[2 * i + 1].1.foreground);
            assert!(
                grid.spans[..i]
                    .iter()
                    .all(|(_, prev)| prev.foreground != style.foreground)
            );
        }
        palette.detail = Color::Reset;
        palette.rule = Color::Reset;
        let mono = paint(grid_row("·░▒▓█".into()), palette);
        assert_eq!(mono.text, "·░▒▓█");
        assert!(
            mono.spans
                .iter()
                .all(|(_, style)| style.foreground == Some(Color::Reset))
        );
    }

    #[test]
    fn rendered_rows_stay_inside_terminal_columns() {
        let mut palette = Palette::named("solitude");
        palette.background = rgb(0x171b26);
        let tm = local_time::local_time(SystemTime::now()).unwrap();
        let mut data = Activity {
            turns: 100,
            chats: 24,
            tokens: 1234567,
            longest: 3900.,
            ..Activity::default()
        };
        data.models.insert("example-model".into(), 92);
        data.tools.insert("read_file".into(), 152);
        data.tools.insert("run_command".into(), 87);
        for d in 0..110 {
            if d % 5 != 1 {
                data.days.insert(ordinal(&tm) - d, d as u64 * 100);
            }
        }
        let panel = Panel::Ready(data, tm);
        for w in [20, 40, 76, 84, 110] {
            let rows = panel.render(w, palette);
            assert_eq!(rows.len(), panel.height(w));
            for row in rows {
                assert!(cells(&row.text) <= w);
                let mut end = 0;
                for (range, _) in row.spans {
                    assert!(range.start >= end && row.text.get(range.clone()).is_some());
                    end = range.end;
                }
            }
        }
    }

    #[test]
    fn saved_turns_keep_library_count_and_exclude_cached_input() {
        let mut data = Activity {
            artifacts: Some(3),
            ..Activity::default()
        };
        data.scan(br#"{"t":"meta"}
{"t":"user"}
{"t":"assistant","model":"alpha"}
{"t":"turn_status","input_tokens":100,"cached_input_tokens":80,"output_tokens":5,"ts":1700000000,"seconds":12}
{"t":"tool_result","name":"read_file"}
{"t":"artifact","artifact_id":"a","revision":1}
{"t":"artifact","artifact_id":"a","revision":2}
{"t":"artifact","artifact_id":"b","revision":1}
{"t":"user"}
{"t":"turn_status","model":"alpha","reasoning_effort":"high","fast_mode":true,"ts":1700000000,"seconds":10}
{"t":"user"}
{"t":"turn_status","model":"alpha","reasoning_effort":"high","fast_mode":false,"ts":1700000000}
{"t":"user"}
{"t":"turn_status","model":"alpha","reasoning_effort":"low","ts":1700000000}
{"t":"user"}
{"t":"turn_status","model":"beta","reasoning_effort":"low","ts":1700000000}
{"t":"turn_sta"#.as_slice()).unwrap();
        assert_eq!(
            (data.tokens, data.turns, data.chats, data.longest),
            (25, 5, 1, 22.0)
        );
        assert_eq!(data.days.values().copied().collect::<Vec<_>>(), [25]);
        let tm = local_time::local_time(SystemTime::now()).unwrap();
        let wide = data.layout(&tm, 110);
        assert!(
            wide.iter()
                .any(|(s, _)| s.starts_with("Activity insights") && s.ends_with("Most used tools"))
        );
        assert!(
            wide.iter()
                .all(|(s, _)| crate::terminal_cells::cells(s) <= 110)
        );
        let rows = data.layout(&tm, 76);
        assert!(
            rows.iter()
                .any(|(s, _)| s.starts_with("Artifacts") && s.ends_with('3'))
        );
        for expected in ["alpha", "80% (4/5)", "Artifacts", "50% (1/2)", "read_file"] {
            assert!(rows.iter().any(|(s, _)| s.contains(expected)), "{expected}");
        }
    }

    #[test]
    fn unmetered_chats_and_undated_usage_match_session_totals() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("first.jsonl"),
            br#"{"t":"meta","id":"first"}
{"t":"user","content":"hello"}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("second.jsonl"),
            br#"{"t":"meta","id":"second"}
{"t":"user","content":"hello"}
{"t":"turn_status","input_tokens":20,"cached_input_tokens":10,"output_tokens":5,"ts":1700000000}
{"t":"background_usage","input_tokens":12,"output_tokens":3}
{"t":"compact","usage":{"input_tokens":5,"output_tokens":2}}
"#,
        )
        .unwrap();
        let data = Activity::load(&dir).unwrap();
        let list = sessions::list(&dir, None).unwrap();
        assert_eq!((data.chats, data.turns), (2, 2));
        assert_eq!(list.len(), data.chats);
        assert_eq!(list.iter().map(|s| s.turns).sum::<usize>(), data.turns);
        let tokens = list
            .iter()
            .map(|s| {
                sessions::usage(&dir, &s.id, false)
                    .unwrap()
                    .totals
                    .displayed_total()
            })
            .sum::<u64>();
        assert_eq!(tokens, data.tokens);
        assert_eq!((data.tokens, data.undated), (37, 22));
        assert_eq!(data.days.values().sum::<u64>(), 15);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn streaks_allow_today_to_be_in_progress() {
        let mut data = Activity::default();
        let start = jan1(2025);
        assert_eq!(start - jan1(2024), 366);
        for d in [-5, -4, -3, -1, 0] {
            data.days.insert(start + d, 10);
        }
        assert_eq!(data.streaks(start + 1), (2, 3));
        assert_eq!(data.streaks(start + 2), (0, 3));
    }

    #[test]
    fn calendar_reflows_without_losing_today_or_drawing_future_days() {
        let mut data = Activity::default();
        let tm = local_time::local_time(SystemTime::now()).unwrap();
        data.days.insert(ordinal(&tm), 100);
        for width in [24, 40, 56, 76, 108, 110] {
            let rows = data.calendar(&tm, width);
            assert!(
                rows.iter()
                    .all(|row| crate::terminal_cells::cells(row) <= width)
            );
            let joined = rows.join("");
            assert_eq!(joined.matches('█').count(), 1);
            assert_eq!(joined.matches('·').count(), 364 + tm.tm_wday as usize);
        }
    }
}
