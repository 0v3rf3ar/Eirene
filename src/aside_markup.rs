use crossterm::style::{Attribute, Color};
use regex::Regex;
use std::ops::Range;
use std::sync::LazyLock;

use crate::{terminal_cells, tui_theme};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Style {
    pub attributes: Vec<Attribute>,
    pub foreground: Option<Color>,
    pub background: Option<Color>,
    pub link: Option<String>,
    pub inline_code: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum CopyText {
    #[default]
    All,
    Decoration,
    Code {
        start: usize,
        end: usize,
        continuation: bool,
    },
    /// A quote line: the leading gutter (`>` markers) is decoration and is
    /// never part of the copied text.
    Quote {
        gutter: usize,
    },
}

#[derive(Clone, Default, PartialEq)]
pub struct Line {
    pub(crate) mermaid: Option<(std::sync::Arc<crate::mermaid::Block>, usize)>,
    pub text: String,
    pub spans: Vec<(Range<usize>, Style)>,
    pub(crate) copy: CopyText,
}

impl Line {
    pub(crate) fn append(&mut self, text: &str, style: &Style) {
        let start = self.text.len();
        self.text.push_str(text);
        if *style != Style::default() && start != self.text.len() {
            self.spans.push((start..self.text.len(), style.clone()));
        }
    }
}

pub fn clean(text: &str) -> String {
    static ESCAPES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|[\x00-\x09\x0b-\x1f\x7f\u{21b5}]").unwrap()
    });
    ESCAPES
        .replace_all(text, "")
        .chars()
        .filter(|ch| *ch == '\n' || !ch.is_control())
        .collect()
}

fn inline(out: &mut Line, input: &str, style: &Style, depth: usize) {
    static INLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"`(?P<code>[^`]+)`",
            r"|\*\*(?P<strong>\S(?:.*?\S)?)\*\*|__(?P<strong2>\S(?:.*?\S)?)__",
            r"|\*(?P<em>[^*\s](?:[^*]*[^*\s])?)\*|_(?P<em2>[^_\s](?:[^_]*[^_\s])?)_",
            r"|~~(?P<strike>\S(?:.*?\S)?)~~|\+\+(?P<underline>\S(?:.*?\S)?)\+\+",
            r"|\[(?P<label>[^\]]+)\]\((?P<url>https?://[^)\s]+)\)|(?P<bare>https?://[^\s<>]+)",
        ))
        .unwrap()
    });
    if depth >= 16 {
        out.append(input, style);
        return;
    }
    let mut at = 0;
    for capture in INLINE.captures_iter(input) {
        let matched = capture.get(0).expect("matched markdown");
        out.append(&input[at..matched.start()], style);
        at = matched.end();
        let mut next = style.clone();
        if let Some(code) = capture.name("code") {
            next.foreground = Some(tui_theme::rgb(0xf0f6fc));
            next.background = Some(tui_theme::rgb(0x3b4149));
            out.append(code.as_str(), &next);
        } else if let Some(url) = capture.name("url").or_else(|| capture.name("bare")) {
            let bare = capture.name("bare").is_some();
            let url = url.as_str();
            let clean = if bare {
                url.trim_end_matches(['.', ',', ';', ':', '!', '?', ')'])
            } else {
                url
            };
            next.foreground = Some(tui_theme::rgb(0x55ffff));
            next.attributes.push(Attribute::Underlined);
            next.link = Some(clean.to_owned());
            if let Some(label) = capture.name("label") {
                inline(out, label.as_str(), &next, depth + 1);
            } else {
                out.append(clean, &next);
                out.append(&url[clean.len()..], style);
            }
        } else {
            for (name, attribute) in [
                ("strong", Attribute::Bold),
                ("strong2", Attribute::Bold),
                ("em", Attribute::Italic),
                ("em2", Attribute::Italic),
                ("strike", Attribute::CrossedOut),
                ("underline", Attribute::Underlined),
            ] {
                if let Some(part) = capture.name(name) {
                    if !next.attributes.contains(&attribute) {
                        next.attributes.push(attribute);
                    }
                    inline(out, part.as_str(), &next, depth + 1);
                    break;
                }
            }
        }
    }
    out.append(&input[at..], style);
}

pub(crate) fn wrap_line(
    line: Line,
    width: usize,
    wrap: impl FnOnce(&str, usize) -> Vec<String>,
) -> Vec<Line> {
    let mut cursor = 0;
    wrap(&line.text, width)
        .into_iter()
        .map(|text| {
            let Some(found) = line.text[cursor..].find(&text) else {
                return Line {
                    text,
                    ..Line::default()
                };
            };
            let start = cursor + found;
            cursor = start + text.len();
            let spans = line
                .spans
                .iter()
                .filter_map(|(range, style)| {
                    let from = range.start.max(start);
                    let to = range.end.min(cursor);
                    (from < to).then(|| (from - start..to - start, style.clone()))
                })
                .collect();
            Line {
                text,
                spans,
                ..Line::default()
            }
        })
        .collect()
}

fn truncate(text: &str, width: usize) -> String {
    let (full, _) = terminal_cells::clip(text, width);
    if full.len() == text.len() {
        full
    } else {
        format!(
            "{}…",
            terminal_cells::clip(&full, width.saturating_sub(1)).0
        )
    }
}

pub fn render(answer: &str, width: usize, wrap: fn(&str, usize) -> Vec<String>) -> Vec<Line> {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:(?P<heading>#{1,6})\s+|(?P<indent>\s*)(?P<item>[-*+]|\d+[.)])\s+|(?P<quote>\s*>\s?))(?P<body>.*)$",
    ).unwrap()
    });
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*(?:```|~~~)\s*([\w+#.\-]*)\s*$").unwrap());
    let mut lines = Vec::<Line>::new();
    let mut source = answer.lines().peekable();
    let dim = Style {
        attributes: vec![Attribute::Dim],
        ..Style::default()
    };
    let normal = Style::default();
    let mut previous_list = false;
    let mut previous_wrapped = false;
    while let Some(text) = source.next() {
        if let Some(fence) = FENCE.captures(text) {
            let language = truncate(&fence[1], width.saturating_sub(6));
            let title = if language.is_empty() {
                "─".to_owned()
            } else {
                format!("─ {language} ")
            };
            let mut top = Line::default();
            let length = title.chars().map(terminal_cells::width).sum::<usize>();
            top.append(
                &format!("╭{title}{}╮", "─".repeat(width.saturating_sub(length + 2))),
                &dim,
            );
            lines.push(top);
            let mut empty = true;
            while let Some(code) = source.next_if(|next| !FENCE.is_match(next)) {
                let mut row = Line::default();
                row.append("│ ", &dim);
                let code = truncate(code, width.saturating_sub(4));
                let cells = code.chars().map(terminal_cells::width).sum::<usize>();
                row.append(
                    &format!("{code}{}", " ".repeat(width.saturating_sub(cells + 4))),
                    &normal,
                );
                row.append(" │", &dim);
                lines.push(row);
                empty = false;
            }
            if empty {
                let mut row = Line::default();
                row.append(&format!("│{}│", " ".repeat(width.saturating_sub(2))), &dim);
                lines.push(row);
            }
            source.next();
            let mut bottom = Line::default();
            bottom.append(&format!("╰{}╯", "─".repeat(width.saturating_sub(2))), &dim);
            lines.push(bottom);
            previous_list = false;
            continue;
        }
        let mut row = Line::default();
        let block = BLOCK.captures(text);
        let mut style = Style::default();
        let mut is_list = false;
        let mut is_heading = false;
        let mut prefix = String::new();
        let mut quoted = false;
        let body = if let Some(block) = block {
            if let Some(heading) = block.name("heading") {
                is_heading = true;
                style.attributes.push(Attribute::Bold);
                if heading.as_str() == "#" {
                    style.attributes.push(Attribute::Underlined);
                }
            } else if let Some(item) = block.name("item") {
                is_list = true;
                let marker = item.as_str();
                let glyph = if matches!(marker, "-" | "*" | "+") {
                    "•"
                } else {
                    marker
                };
                prefix = format!("{}{glyph} ", &block["indent"]);
            } else {
                quoted = true;
                prefix = "> ".to_owned();
                style.attributes.extend([Attribute::Dim, Attribute::Italic]);
            }
            block.name("body").expect("block body").as_str()
        } else {
            text
        };
        inline(&mut row, body, &style, 0);
        let limit = width.min(88);
        let prefix_cells = prefix.chars().map(terminal_cells::width).sum::<usize>();
        let prefix_cells = prefix_cells.min(limit.saturating_sub(1));
        let mut rendered = wrap_line(row, limit - prefix_cells, wrap);
        if prefix_cells > 0 {
            for (index, row) in rendered.iter_mut().enumerate() {
                let head = if quoted || index == 0 {
                    terminal_cells::clip(&prefix, prefix_cells).0
                } else {
                    " ".repeat(prefix_cells)
                };
                let bytes = head.len();
                row.text.insert_str(0, &head);
                for (range, _) in &mut row.spans {
                    range.start += bytes;
                    range.end += bytes;
                }
                if index == 0 || quoted {
                    row.spans.insert(0, (0..bytes, dim.clone()));
                }
            }
        }
        let wrapped = rendered.len() > 1;
        if lines
            .last()
            .is_some_and(|line| !line.text.trim().is_empty())
            && !text.trim().is_empty()
            && ((is_list && (!previous_list || previous_wrapped || wrapped))
                || (previous_list && !is_list && !text.starts_with(char::is_whitespace)))
        {
            lines.push(Line::default());
        }
        if !text.trim().is_empty() || lines.last().is_none_or(|line| !line.text.trim().is_empty()) {
            lines.append(&mut rendered);
        }
        if is_heading && source.peek().is_some() {
            lines.push(Line::default());
        }
        previous_list = is_list;
        previous_wrapped = wrapped;
    }
    lines
}
