//! A fixed-height sandbox overview. Like the usage panel it lays itself out
//! from structured fields, never by wrapping a plain report, so a long path or
//! a probe note can never push the frame apart. Rows carry typed spans: the
//! popup paints titles, labels and the filled meter in the theme accent and
//! values in `Palette::panel_pair`'s second color, so the two sides of every
//! row read as two clearly different colors on any theme.
use super::wrap_notice;
use crate::aside_markup::{Line, Style};
use crate::terminal_cells::{cells, fit, pair};
use crate::tui_theme::Palette;
use crossterm::style::Attribute;
use std::ops::Range;

const HINT: &str = "Use /permissions to change access for this process.";

/// What a span stands for, so the popup renderer can pick its color.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Role {
    Title,
    Label,
    Value,
    Track,
}

pub(super) struct Row {
    pub text: String,
    pub spans: Vec<(Range<usize>, Role)>,
}

/// One popup body line: its text plus the bold ranges it keeps.
type Body = (String, Vec<Range<usize>>);

/// Turn laid-out rows into popup body lines plus colored markup. The bold
/// ranges stay empty; the markup owns all styling so labels and values can
/// carry two different colors.
pub(super) fn render(rows: &[Row], palette: Palette) -> (Vec<Body>, Vec<Line>) {
    let (accent, second) = palette.panel_pair();
    let mut body = Vec::new();
    let mut markup = Vec::new();
    for row in rows {
        let spans = row
            .spans
            .iter()
            .map(|(range, role)| {
                let style = match role {
                    Role::Title | Role::Label => Style {
                        attributes: vec![Attribute::NormalIntensity, Attribute::Bold],
                        foreground: Some(accent),
                        ..Style::default()
                    },
                    Role::Value => Style {
                        attributes: vec![Attribute::NormalIntensity],
                        foreground: Some(second),
                        ..Style::default()
                    },
                    Role::Track => Style {
                        attributes: vec![Attribute::Dim],
                        ..Style::default()
                    },
                };
                (range.clone(), style)
            })
            .collect();
        body.push((row.text.clone(), Vec::new()));
        markup.push(Line {
            text: row.text.clone(),
            spans,
            ..Line::default()
        });
    }
    (body, markup)
}

pub(super) struct Panel {
    pub permission: String,
    pub runtime: String,
    pub status: String,
    pub workspace: String,
    pub mode: String,
    pub edits: String,
    pub external: String,
    pub network: String,
    pub notes: Vec<String>,
}

impl Panel {
    /// Build a panel from the structured payload of a `Popup` event. Returns
    /// `None` for any other payload so callers keep the plain text rendering.
    pub(super) fn from_value(value: &serde_json::Value) -> Option<Panel> {
        if value["kind"].as_str()? != "sandbox" {
            return None;
        }
        let text = |field: &str| {
            value[field]
                .as_str()
                .map(|text| crate::terminal_text(text).to_owned())
                .unwrap_or_default()
        };
        Some(Panel {
            permission: text("permission"),
            runtime: text("runtime"),
            status: text("status"),
            workspace: text("workspace"),
            mode: text("mode"),
            edits: text("edits"),
            external: text("external"),
            network: text("network"),
            notes: value["notes"]
                .as_array()
                .map(|notes| {
                    notes
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(|note| crate::terminal_text(note).to_owned())
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    pub fn size(width: u16, height: u16) -> (usize, usize) {
        let w = usize::from(width.saturating_sub(4)).clamp(1, 68);
        let h = usize::from(height.saturating_sub(2)).clamp(2, 20);
        (w, h)
    }

    pub fn layout(&self, width: u16, height: u16) -> Vec<Row> {
        let (w, h) = Self::size(width, height);
        self.overview(w, h)
            .into_iter()
            .take(h)
            .map(|row| {
                let text = fit(&row.text, w);
                // Clipping moves the line end into multi-byte characters; snap
                // every span back to a boundary so the renderer can slice it.
                let spans = row
                    .spans
                    .into_iter()
                    .filter_map(|(span, role)| {
                        let mut start = span.start.min(text.len());
                        while start > 0 && !text.is_char_boundary(start) {
                            start -= 1;
                        }
                        let mut end = span.end.min(text.len());
                        while end < text.len() && !text.is_char_boundary(end) {
                            end += 1;
                        }
                        (start < end).then_some((start..end, role))
                    })
                    .collect();
                Row { text, spans }
            })
            .collect()
    }

    fn overview(&self, w: usize, h: usize) -> Vec<Row> {
        let mut title = String::from("Sandbox");
        if !self.status.is_empty() {
            title.push_str(" · ");
            title.push_str(&self.status);
        }
        let title = title.trim_end().to_owned();
        let length = title.len();
        let mut rows = vec![Row {
            text: title,
            spans: vec![(0..length, Role::Title)],
        }];
        let blank = || Row {
            text: String::new(),
            spans: Vec::new(),
        };
        let mut room = h.saturating_sub(rows.len());
        if room >= 2 {
            rows.push(blank());
            room -= 1;
            rows.push(self.access(w));
            room -= 1;
            if room > 1 {
                rows.push(blank());
                room -= 1;
            }
        } else if room >= 1 {
            rows.push(self.access(w));
            room -= 1;
        }
        let facts = [
            ("Runtime", self.runtime.as_str()),
            ("Edits", self.edits.as_str()),
            ("Network", self.network.as_str()),
            ("External", self.external.as_str()),
            ("Mode", self.mode.as_str()),
            ("Workspace", self.workspace.as_str()),
        ];
        for (key, value) in facts {
            if room == 0 || value.is_empty() {
                continue;
            }
            rows.push(self.fact(key, value, w));
            room -= 1;
        }
        let mut notes = Vec::new();
        for note in &self.notes {
            notes.extend(wrap_notice(note, w));
        }
        let mut tail: Vec<Row> = Vec::new();
        if !notes.is_empty() {
            if room >= notes.len() + 2 {
                tail.push(Row {
                    text: "─".repeat(w),
                    spans: Vec::new(),
                });
            }
            tail.extend(notes.into_iter().map(|note| Row {
                text: note,
                spans: Vec::new(),
            }));
        }
        tail.extend(wrap_notice(HINT, w).into_iter().map(|line| Row {
            text: line,
            spans: Vec::new(),
        }));
        for row in tail {
            if room == 0 {
                break;
            }
            rows.push(row);
            room -= 1;
        }
        rows
    }

    // The access meter: one third of the bar per permission level. The filled
    // part reads as an accent label; the empty track stays dim.
    fn access(&self, w: usize) -> Row {
        const KEY: &str = "Access";
        let (label, level) = match self.permission.as_str() {
            "read-only" => ("Read only", 1usize),
            "danger-full-access" => ("Full access", 3),
            _ => ("Workspace write", 2),
        };
        let bars = w.saturating_sub(cells(KEY) + cells(label) + 6);
        if bars < 6 {
            let text = pair(KEY, label, w);
            let spans = if text.starts_with(KEY) {
                vec![(0..KEY.len(), Role::Label)]
            } else {
                Vec::new()
            };
            return Row { text, spans };
        }
        let fill = (bars * level / 3).clamp(1, bars);
        let bar = format!("{}{}", "━".repeat(fill), "┄".repeat(bars - fill));
        let meter = format!("{KEY:<6}  {bar}");
        let line = pair(&meter, label, w);
        let start = cells(KEY) + 2;
        let unit = "━".len();
        let mut spans = vec![
            (0..KEY.len(), Role::Label),
            (start..start + fill * unit, Role::Label),
            (start + fill * unit..start + bars * unit, Role::Track),
        ];
        if line.ends_with(label) {
            spans.push((line.len() - label.len()..line.len(), Role::Value));
        }
        Row { text: line, spans }
    }

    // Labels keep their column; long values such as workspace paths are the
    // ones that get clipped. Labels take the accent, values the second color.
    fn fact(&self, key: &str, value: &str, w: usize) -> Row {
        const COLUMN: usize = 10;
        if w > COLUMN {
            let value = fit(value, w - COLUMN);
            let mut text = String::from(key);
            text.push_str(&" ".repeat(COLUMN - key.len()));
            text.push_str(&value);
            let length = text.len();
            Row {
                text,
                spans: vec![(0..COLUMN, Role::Label), (COLUMN..length, Role::Value)],
            }
        } else {
            let text = pair(key, value, w);
            let spans = if text.starts_with(key) {
                vec![(0..key.len(), Role::Label)]
            } else {
                Vec::new()
            };
            Row { text, spans }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{KeyCode, ReferencePopup};
    use super::*;
    use crossterm::style::Color;

    fn sample() -> Panel {
        Panel {
            permission: "workspace-write".into(),
            runtime: "eirene sandbox / Linux".into(),
            status: "Ready".into(),
            workspace: "/home/s3p/Projects/eirene".into(),
            mode: "auto".into(),
            edits: "Approval required".into(),
            external: "Limited reads, protected paths masked".into(),
            network: "Disabled for shell commands".into(),
            notes: vec![
                "Kernel isolation is available.".into(),
                "Display variables absent.".into(),
                "XDG runtime directory reports writable.".into(),
                "Process lists may be isolated from the host.".into(),
            ],
        }
    }

    fn popup(panel: Panel) -> ReferencePopup {
        ReferencePopup {
            heatmap: None,
            help: None,
            usage: None,
            sandbox: Some(Box::new(panel)),
            process: None,
            memory: None,
            status: None,
            title: "Sandbox".into(),
            body: String::new(),
            offset: 0,
            position: None,
            drag: None,
        }
    }

    #[test]
    fn sandbox_fits_every_popup_size_and_never_scrolls() {
        let mut popup = popup(sample());
        for w in [8, 18, 24, 32, 40, 44, 55, 61, 70, 80, 132] {
            for h in [6, 8, 10, 12, 15, 16, 19, 24, 40] {
                assert!(!popup.overflows(w, h));
                popup.scroll(KeyCode::Down, w, h);
                assert_eq!(popup.offset, 0);
                let overlay = popup.overlay(w, h, Palette::named("dracula"));
                assert!(overlay.scrollbar.is_none());
                assert!(
                    overlay.width <= w
                        && overlay.top as usize + overlay.body.len() + 2 <= h as usize
                );
                for (index, line) in overlay.body.iter().enumerate() {
                    assert!(cells(line) + 4 <= overlay.width as usize, "{line}");
                    if let Some(markup) = overlay.aside_markup.get(index) {
                        let mut cursor = 0;
                        for (span, _) in &markup.spans {
                            assert!(span.start >= cursor && line.get(span.clone()).is_some());
                            cursor = span.end;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sandbox_shows_status_access_and_facts() {
        let text = popup(sample())
            .overlay(80, 24, Palette::named("dracula"))
            .body
            .join("\n");
        for key in [
            "Sandbox · Ready",
            "Access",
            "Workspace write",
            "eirene sandbox / Linux",
            "Approval required",
            "Disabled for shell commands",
            "Kernel isolation is available.",
            HINT,
        ] {
            assert!(text.contains(key), "{key}");
        }
        let line = text.lines().find(|line| line.contains("Access")).unwrap();
        assert!(line.contains('━') && line.contains('┄'));
    }

    #[test]
    fn panel_text_uses_two_distinct_colors() {
        let palette = crate::tui_theme::test_palette("dracula");
        let (accent, second) = palette.panel_pair();
        let rows = sample().layout(80, 24);
        let (body, markup) = render(&rows, palette);
        assert!(
            body.iter().all(|(_, bold)| bold.is_empty()),
            "the markup owns all sandbox styling"
        );
        let title = &markup[0];
        assert_eq!(
            title.spans,
            vec![(
                0..title.text.len(),
                Style {
                    attributes: vec![Attribute::NormalIntensity, Attribute::Bold],
                    foreground: Some(accent),
                    ..Style::default()
                }
            )]
        );
        let fact = markup
            .iter()
            .find(|line| line.text.starts_with("Runtime"))
            .unwrap();
        let colors: Vec<_> = fact
            .spans
            .iter()
            .filter_map(|(_, style)| style.foreground)
            .collect();
        assert_eq!(colors, vec![accent, second]);
        if accent != Color::Reset && second != Color::Reset {
            assert_ne!(accent, second, "labels and values must differ");
        }
        // The meter paints its filled part as an accent label and leaves the
        // empty track dim.
        let meter = markup
            .iter()
            .find(|line| line.text.contains("Access"))
            .unwrap();
        let accent_spans: Vec<&Range<usize>> = meter
            .spans
            .iter()
            .filter(|(_, style)| style.foreground == Some(accent))
            .map(|(range, _)| range)
            .collect();
        assert_eq!(accent_spans.len(), 2, "the key and the filled bar");
        let fill = meter.text.get(accent_spans[1].clone()).unwrap();
        assert!(fill.chars().all(|ch| ch == '━'), "{fill}");
        assert!(
            meter
                .spans
                .iter()
                .any(|(_, style)| style.attributes.contains(&Attribute::Dim)),
            "the empty track stays dim"
        );
    }

    #[test]
    fn access_meter_grows_with_the_permission_level() {
        let bars = |permission: &str| {
            let mut panel = sample();
            panel.permission = permission.into();
            let row = panel
                .layout(80, 24)
                .into_iter()
                .find(|row| row.text.contains("Access"))
                .map(|row| row.text)
                .unwrap();
            row.chars().filter(|ch| *ch == '━').count()
        };
        let read_only = bars("read-only");
        let workspace_write = bars("workspace-write");
        let full = bars("danger-full-access");
        assert!(read_only < workspace_write && workspace_write < full);
        // 68 inner columns minus the key, both gaps and the longest label.
        assert_eq!(full, 68 - 6 - 11 - 6);
    }

    #[test]
    fn full_access_reports_the_host_runtime() {
        let mut panel = sample();
        panel.permission = "danger-full-access".into();
        panel.status = "Full access".into();
        panel.runtime = "Host (no isolation)".into();
        panel.external = "Allowed".into();
        panel.network = "Enabled".into();
        let text = panel
            .layout(80, 24)
            .into_iter()
            .map(|row| row.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Sandbox · Full access"));
        assert!(text.contains("Host (no isolation)"));
        assert!(!text.contains("Workspace write"));
    }

    #[test]
    fn panel_parses_only_its_own_payload() {
        assert!(Panel::from_value(&serde_json::json!({"kind": "other"})).is_none());
        assert!(Panel::from_value(&serde_json::json!({"kind": "sandbox"})).is_some());
        let panel = Panel::from_value(&serde_json::json!({
            "kind": "sandbox",
            "permission": "read-only",
            "runtime": "eirene sandbox / Linux",
            "status": "Ready",
            "workspace": "/tmp/project",
            "mode": "plan",
            "edits": "Blocked",
            "external": "Limited reads, protected paths masked",
            "network": "Disabled for shell commands",
            "notes": ["Kernel isolation is available.", 7],
        }))
        .unwrap();
        assert_eq!(panel.permission, "read-only");
        assert_eq!(panel.notes, ["Kernel isolation is available."]);
    }
}
