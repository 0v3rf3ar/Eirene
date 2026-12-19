use crate::aside_markup::{Line, Style};
use crate::tui_theme::{ActivityState, Palette};
use crossterm::style::Attribute;

// Preserve the CLI's extra plugin, MCP and crash report rows, but put the
// outcome first so it is visible even when the checks fill several pages.
pub(super) fn body(text: String) -> String {
    if text.starts_with('{')
        && let Ok(report) = serde_json::from_str::<serde_json::Value>(&text)
    {
        return serde_json::to_string_pretty(&report).unwrap_or(text);
    }
    let Some(report) = text.strip_prefix("eirene diagnostics\n") else {
        return text;
    };
    let Some((rows, result)) = report.rsplit_once("\n  Result: ") else {
        return text;
    };
    let mut body = format!("Result: {result}\n");
    for row in rows.lines() {
        let row = row.strip_prefix("  ").unwrap_or(row);
        if row.starts_with("Version:") || row.starts_with("Sessions:") {
            body.push('\n');
        }
        body.push('\n');
        body.push_str(row);
        if row.starts_with("Workspace:") {
            body.push('\n');
        }
    }
    body
}

pub(super) fn style(text: &str, palette: Palette) -> Line {
    let mut line = Line {
        text: text.into(),
        ..Line::default()
    };
    let mut bold = |range, color| {
        line.spans.push((
            range,
            Style {
                foreground: Some(color),
                attributes: vec![Attribute::NormalIntensity, Attribute::Bold],
                ..Style::default()
            },
        ));
    };
    let status = text.split_whitespace().next().unwrap_or("");
    let state = match status {
        "OK" => Some(ActivityState::Success),
        "WARNING" => Some(ActivityState::Cancelled),
        "ERROR" => Some(ActivityState::Failed),
        "INFO" => Some(ActivityState::Running),
        _ => None,
    };
    if text.starts_with("Result: ") {
        let state = if text.contains("problems found") {
            ActivityState::Failed
        } else if text.contains("with warnings") {
            ActivityState::Cancelled
        } else {
            ActivityState::Success
        };
        bold(0..text.len(), palette.activity_indicator(state));
    } else if (state.is_some() || status == "SKIPPED") && text.starts_with(status) {
        let color = state.map_or(palette.detail, |s| palette.activity_indicator(s));
        bold(0..status.len(), color);
        // The CLI uses a nine-cell status column and an 18-cell check name.
        if let Some(name) = text.get(9..) {
            let end = name.char_indices().nth(18).map_or(name.len(), |(i, _)| i);
            bold(9..9 + name[..end].trim_end().len(), palette.foreground);
        }
    } else if let Some((key, _)) = text.split_once(':')
        && !key.contains(char::is_whitespace)
    {
        bold(0..key.len(), palette.reply_accent());
    }
    line
}
