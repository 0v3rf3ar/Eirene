use crate::terminal_cells::cells;
use std::sync::LazyLock;

use crossterm::style::{Attribute, Color};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use regex::Regex;
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use crate::aside_markup::{CopyText, Line, Style, clean, wrap_line};
use crate::{terminal_cells, tui_theme};

type Wrap = fn(&str, usize) -> Vec<String>;

pub(crate) static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

pub(crate) fn syntax_theme() -> &'static syntect::highlighting::Theme {
    syntax_theme_for("base16-ocean.dark")
}

fn syntax_theme_for(name: &str) -> &'static syntect::highlighting::Theme {
    static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
    &THEMES.themes[name]
}

fn parser(text: &str) -> Parser<'_> {
    Parser::new_ext(
        text,
        Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_GFM,
    )
}

pub fn plain(text: &str) -> String {
    let source = clean(text);
    let mut plain = String::new();
    for event in parser(&source) {
        match event {
            Event::Text(text) | Event::Code(text) => plain.push_str(&text),
            Event::SoftBreak
            | Event::HardBreak
            | Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::Item
                | TagEnd::TableCell
                | TagEnd::CodeBlock,
            ) => plain.push(' '),
            _ => {}
        }
    }
    clean(&plain)
}

fn dim() -> Style {
    Style {
        attributes: vec![Attribute::Dim],
        ..Default::default()
    }
}

fn add_attribute(style: &mut Style, attribute: Attribute) {
    if !style.attributes.contains(&attribute) {
        style.attributes.push(attribute);
    }
}

fn link_style(style: &mut Style, url: &str, accent: Color) {
    add_attribute(style, Attribute::Underlined);
    style.foreground = (accent != Color::Reset).then_some(accent);
    if !url.is_empty()
        && !url.starts_with('#')
        && !url.contains(char::is_control)
        && (external_link(url)
            || url.starts_with("file:///")
            || url.starts_with("file://localhost/")
            || !url.split('/').next().unwrap_or("").contains(':')
            || url.split_once(':').is_some_and(|(_, suffix)| {
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit() || b == b':')
            }))
    {
        style.link = Some(url.to_owned());
    }
}

pub(crate) fn external_link(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        ["http", "https", "mailto"]
            .iter()
            .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    }) && !url.contains(|ch: char| ch.is_control() || ch.is_whitespace())
}

fn append_text(line: &mut Line, text: &str, style: &Style, accent: Color) {
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\bhttps?://[^\s<>]+"#).expect("URL pattern"));
    let text = clean(text);
    if style.attributes.contains(&Attribute::Underlined) {
        line.append(&text, style);
        return;
    }
    let mut start = 0;
    for url in URL.find_iter(&text) {
        line.append(&text[start..url.start()], style);
        let mut link = style.clone();
        let address = url
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        link_style(&mut link, address, accent);
        line.append(address, &link);
        start = url.start() + address.len();
    }
    line.append(&text[start..], style);
}

fn append_line(target: &mut Line, mut source: Line) {
    let offset = target.text.len();
    target.text.push_str(&source.text);
    target.spans.extend(
        source
            .spans
            .drain(..)
            .map(|(range, style)| (range.start + offset..range.end + offset, style)),
    );
}

fn push_gap(output: &mut Vec<Line>) {
    if output.last().is_some_and(|row| !row.text.is_empty()) {
        output.push(Line::default());
    }
}

struct Table {
    align: Vec<Alignment>,
    rows: Vec<Vec<Line>>,
    row: Vec<Line>,
}

impl Table {
    fn render(self, output: &mut Vec<Line>, width: usize, wrap: Wrap) {
        let count = self.align.len();
        if count == 0 {
            return;
        }
        let budget = width.saturating_sub(2 * count + 2 * (count - 1));
        let mut widths = vec![2; count];
        let mut floors = widths.clone();
        for row in &self.rows {
            for ((natural, floor), cell) in widths.iter_mut().zip(&mut floors).zip(row) {
                *natural = (*natural).max(cells(&cell.text));
                *floor = (*floor).max(cell.text.split_whitespace().map(cells).max().unwrap_or(0));
            }
        }
        if floors.iter().sum::<usize>() > budget {
            self.render_records(output, width, wrap);
            return;
        }
        let mut cap = 0..=budget;
        while cap.start() < cap.end() {
            let middle = (*cap.start() + *cap.end()).div_ceil(2);
            let total: usize = widths
                .iter()
                .zip(&floors)
                .map(|(&natural, &floor)| natural.min(middle.max(floor)))
                .sum();
            cap = if total > budget {
                *cap.start()..=middle - 1
            } else {
                middle..=*cap.end()
            };
        }
        let cap = *cap.start();
        let capped_width = |natural: usize, floor: usize| natural.min(cap.max(floor));
        let mut extra = budget
            - widths
                .iter()
                .zip(&floors)
                .map(|(&natural, &floor)| capped_width(natural, floor))
                .sum::<usize>();
        for (natural, floor) in widths.iter_mut().zip(floors) {
            let fitted = capped_width(*natural, floor);
            let grow = extra > 0 && fitted == cap && fitted < *natural;
            *natural = fitted + usize::from(grow);
            extra -= usize::from(grow);
        }
        let header_only = self.rows.len() == 1;
        for (index, row) in self.rows.into_iter().enumerate() {
            if index != 0 {
                let rule = if index == 1 { "━" } else { "─" };
                table_rule(output, &widths, rule);
            }
            let mut columns: Vec<_> = row
                .into_iter()
                .zip(&widths)
                .map(|(cell, &width)| wrap_line(cell, width, wrap).into_iter())
                .collect();
            let height = columns
                .iter()
                .map(ExactSizeIterator::len)
                .max()
                .unwrap_or(1);
            for _ in 0..height {
                let mut line = Line::default();
                for ((column, width), align) in columns.iter_mut().zip(&widths).zip(&self.align) {
                    let value = column.next().unwrap_or_default();
                    let pad = width.saturating_sub(cells(&value.text));
                    let leading = match align {
                        Alignment::Center => pad / 2,
                        Alignment::Right => pad,
                        _ => 0,
                    };
                    line.text.push_str(&" ".repeat(1 + leading));
                    append_line(&mut line, value);
                    line.text.push_str(&" ".repeat(3 + pad - leading));
                }
                line.text.truncate(line.text.trim_end().len());
                output.push(line);
            }
        }
        if header_only {
            table_rule(output, &widths, "━");
        }
    }

    fn render_records(self, output: &mut Vec<Line>, width: usize, wrap: Wrap) {
        let mut rows = self.rows.into_iter();
        let Some(headers) = rows.next() else { return };
        if rows.len() == 0 {
            let mut heading = Line::default();
            for header in headers {
                heading.append("| ", &dim());
                append_line(&mut heading, header);
                heading.append(" ", &dim());
            }
            heading.append("|", &dim());
            output.extend(wrap_line(heading, width, wrap));
            return;
        }
        let label_width = headers
            .iter()
            .map(|label| cells(&label.text))
            .max()
            .unwrap_or(0);
        let aligned = label_width + 15 <= width;
        for (index, row) in rows.enumerate() {
            if index != 0 {
                table_rule(output, &[width.saturating_sub(2)], "─");
            }
            for (label, value) in headers.iter().zip(row) {
                let mut prefix = Line::default();
                let indent = if aligned {
                    prefix.text.push(' ');
                    append_line(&mut prefix, label.clone());
                    prefix
                        .text
                        .push_str(&" ".repeat(label_width - cells(&label.text) + 2));
                    label_width + 3
                } else {
                    for label in wrap_line(label.clone(), width.saturating_sub(1).max(1), wrap) {
                        let mut line = Line {
                            text: " ".into(),
                            ..Default::default()
                        };
                        append_line(&mut line, label);
                        output.push(line);
                    }
                    2.min(width.saturating_sub(1))
                };
                for (line_index, contents) in
                    wrap_line(value, width.saturating_sub(indent).max(1), wrap)
                        .into_iter()
                        .enumerate()
                {
                    let mut line = if aligned && line_index == 0 {
                        std::mem::take(&mut prefix)
                    } else {
                        Line {
                            text: " ".repeat(indent),
                            ..Default::default()
                        }
                    };
                    append_line(&mut line, contents);
                    output.push(line);
                }
            }
        }
    }
}

fn table_rule(output: &mut Vec<Line>, widths: &[usize], rule: &str) {
    let mut line = Line {
        copy: CopyText::Decoration,
        ..Line::default()
    };
    let text = widths
        .iter()
        .map(|width| rule.repeat(width + 2))
        .collect::<Vec<_>>()
        .join("  ");
    line.append(&text, &dim());
    output.push(line);
}

fn code_block(
    output: &mut Vec<Line>,
    language: &str,
    code: &str,
    width: usize,
    wrap: Wrap,
    palette: tui_theme::Palette,
) {
    let syntax_theme = if palette.light_background() {
        syntax_theme_for("InspiredGitHub")
    } else {
        syntax_theme()
    };
    let accent = palette.reply_accent();
    let mut highlighter = (!language.is_empty() && accent != Color::Reset)
        .then(|| SYNTAX.find_syntax_by_token(language))
        .flatten()
        .map(|syntax| HighlightLines::new(syntax, syntax_theme));
    let border = Style {
        foreground: (accent != Color::Reset).then_some(accent),
        ..dim()
    };
    let language = terminal_cells::clip(language, width.saturating_sub(6)).0;
    let label = if language.is_empty() {
        "─".to_owned()
    } else {
        format!("─ {language} ")
    };
    let mut top = Line {
        copy: CopyText::Decoration,
        ..Line::default()
    };
    top.append(
        &format!(
            "╭{label}{}╮",
            "─".repeat(width.saturating_sub(cells(&label) + 2))
        ),
        &border,
    );
    output.push(top);
    for source in LinesWithEndings::from(code) {
        let mut styled = Line::default();
        if let Some(parts) = highlighter
            .as_mut()
            .and_then(|highlighter| highlighter.highlight_line(source, &SYNTAX).ok())
        {
            for (highlight, part) in parts {
                let color = highlight.foreground;
                styled.append(
                    part.trim_end_matches('\n'),
                    &Style {
                        foreground: Some(
                            if Some(color) == syntax_theme.settings.foreground
                                && palette.foreground != Color::Reset
                            {
                                palette.foreground
                            } else {
                                Color::Rgb {
                                    r: color.r,
                                    g: color.g,
                                    b: color.b,
                                }
                            },
                        ),
                        ..Default::default()
                    },
                );
            }
        } else {
            styled.text.push_str(source.trim_end_matches('\n'));
        }
        for (index, content) in wrap_line(styled, width.saturating_sub(4).max(1), wrap)
            .into_iter()
            .enumerate()
        {
            let padding = width.saturating_sub(cells(&content.text) + 4);
            let mut row = Line::default();
            row.append("│ ", &border);
            let start = row.text.len();
            append_line(&mut row, content);
            row.copy = CopyText::Code {
                start,
                end: row.text.len(),
                continuation: index != 0,
            };
            row.append(&format!("{} │", " ".repeat(padding)), &border);
            output.push(row);
        }
    }
    let mut bottom = Line {
        copy: CopyText::Decoration,
        ..Line::default()
    };
    bottom.append(
        &format!("╰{}╯", "─".repeat(width.saturating_sub(2))),
        &border,
    );
    output.push(bottom);
}

struct Renderer {
    palette: tui_theme::Palette,
    output: Vec<Line>,
    line: Line,
    width: usize,
    word_wrap: Wrap,
    code_wrap: Wrap,
    styles: Vec<Style>,
    html_styles: Vec<Attribute>,
    lists: Vec<Option<u64>>,
    items: Vec<(String, bool)>,
    quotes: usize,
    code: Option<(String, String)>,
    table: Option<Table>,
}

impl Renderer {
    fn style(&self) -> Style {
        self.styles.last().cloned().unwrap_or_default()
    }

    fn inline_style(&self) -> Style {
        let mut style = self.style();
        for &attribute in &self.html_styles {
            add_attribute(&mut style, attribute);
        }
        style
    }

    fn styled(&mut self, attribute: Attribute) {
        let mut style = self.style();
        add_attribute(&mut style, attribute);
        self.styles.push(style);
    }

    fn accent(&self) -> Option<Color> {
        let color = self.palette.reply_accent();
        (color != Color::Reset).then_some(color)
    }

    fn accent_bold(&mut self) {
        let mut style = self.style();
        add_attribute(&mut style, Attribute::Bold);
        style.foreground = self.accent();
        self.styles.push(style);
    }

    fn flush(&mut self) {
        self.flush_with_paragraphs(false);
    }

    fn flush_with_paragraphs(&mut self, separate_sentences: bool) {
        if self.line.text.is_empty() {
            return;
        }
        let depth = self.quotes.min(self.width / 4);
        let quote = if depth == 0 {
            String::new()
        } else {
            format!("{} ", ">".repeat(depth))
        };
        let quote_style = match self.accent() {
            Some(accent) => Style {
                foreground: Some(accent),
                ..Default::default()
            },
            None => dim(),
        };
        let indent = "  ".repeat(self.items.len().saturating_sub(1).min(self.width / 8));
        let limit = self.width.min(88);
        let (first, rest) = if let Some((marker, used)) = self.items.last_mut() {
            let marker = terminal_cells::clip(
                marker,
                limit.saturating_sub(cells(&quote) + indent.len() + 1),
            )
            .0;
            let rest = " ".repeat(cells(&marker));
            let first = if std::mem::replace(used, true) {
                rest.clone()
            } else {
                marker
            };
            (first, rest)
        } else {
            (String::new(), String::new())
        };
        let room = limit
            .saturating_sub(cells(&quote) + indent.len() + cells(&first))
            .max(1);
        let protected: Vec<_> = if separate_sentences {
            self.line
                .spans
                .iter()
                .filter(|(_, style)| style.link.is_some() || style.inline_code)
                .map(|(span, _)| span.clone())
                .collect()
        } else {
            Vec::new()
        };
        let wrap = |text: &str, width| {
            if !separate_sentences {
                return (self.word_wrap)(text, width);
            }
            static END: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"(?:[.!?]+["'”’»）)]*\s+|[。！？]+["'”’»）)]*\s*)"#)
                    .expect("sentence boundary")
            });
            let mut rows = Vec::new();
            let mut start = 0;
            for boundary in END.find_iter(text) {
                let end = boundary.start() + boundary.as_str().trim_end().len();
                let word = text[..end].split_whitespace().next_back().unwrap_or("");
                if boundary.end() == text.len()
                    || matches!(
                        word,
                        "e.g." | "i.e." | "Mr." | "Mrs." | "Ms." | "Dr." | "Prof." | "vs."
                    )
                    || protected
                        .iter()
                        .any(|span| span.start < end && span.end > end)
                {
                    continue;
                }
                rows.extend((self.word_wrap)(&text[start..end], width));
                rows.push(String::new());
                start = boundary.end();
            }
            rows.extend((self.word_wrap)(&text[start..], width));
            rows
        };
        let line = std::mem::take(&mut self.line);
        for (index, value) in wrap_line(line, room, wrap).into_iter().enumerate() {
            let mut line = Line::default();
            line.append(&quote, &quote_style);
            line.append(&indent, &dim());
            line.append(if index == 0 { &first } else { &rest }, &dim());
            append_line(&mut line, value);
            if depth > 0 {
                line.copy = CopyText::Quote {
                    gutter: quote.len(),
                };
            }
            self.output.push(line);
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                self.flush();
                push_gap(&mut self.output);
                self.accent_bold();
                if level == HeadingLevel::H1 {
                    add_attribute(
                        self.styles.last_mut().expect("heading style"),
                        Attribute::Underlined,
                    );
                }
            }
            Event::Start(Tag::BlockQuote(kind)) => {
                self.flush();
                push_gap(&mut self.output);
                self.quotes += 1;
                self.styled(Attribute::Italic);
                add_attribute(self.styles.last_mut().expect("quote style"), Attribute::Dim);
                if let Some(kind) = kind {
                    let style = self.style();
                    self.line.append(&format!("{kind:?}"), &style);
                    self.flush();
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                self.flush();
                push_gap(&mut self.output);
                let language = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((language, String::new()));
            }
            Event::Start(Tag::List(start)) => {
                self.flush();
                if self.lists.is_empty() {
                    push_gap(&mut self.output);
                }
                self.lists.push(start);
            }
            Event::Start(Tag::Item) => {
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}. ");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "• ".to_owned(),
                };
                self.items.push((marker, false));
            }
            Event::Start(Tag::Table(align)) => {
                self.flush();
                push_gap(&mut self.output);
                self.table = Some(Table {
                    align,
                    rows: Vec::new(),
                    row: Vec::new(),
                });
            }
            Event::Start(Tag::TableHead) => self.accent_bold(),
            Event::Start(Tag::Emphasis) => self.styled(Attribute::Italic),
            Event::Start(Tag::Strong) => self.accent_bold(),
            Event::Start(Tag::Strikethrough) => self.styled(Attribute::CrossedOut),
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                let mut style = self.style();
                link_style(&mut style, &dest_url, self.palette.reply_accent());
                self.styles.push(style);
            }
            Event::Start(Tag::FootnoteDefinition(label)) => {
                self.flush();
                push_gap(&mut self.output);
                self.line.append(&format!("[{label}] "), &dim());
            }
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if let Some((_, code)) = &mut self.code {
                    code.push_str(&text);
                } else {
                    let style = self.inline_style();
                    append_text(&mut self.line, &text, &style, self.palette.reply_accent());
                }
            }
            Event::Code(code) => {
                let mut style = self.inline_style();
                if style.link.is_none() {
                    let color = self.palette.inline_code();
                    style.foreground = (color != Color::Reset).then_some(color);
                }
                if style.foreground.is_none() && style.background.is_none() {
                    // No color is available to set the code apart (NO_COLOR),
                    // so fall back to the reverse highlight.
                    add_attribute(&mut style, Attribute::Reverse);
                }
                style.inline_code = true;
                self.line.append(&clean(&code), &style);
            }
            Event::SoftBreak | Event::HardBreak => {
                self.flush_with_paragraphs(self.items.is_empty() && self.quotes == 0);
            }
            Event::Rule => {
                self.flush();
                push_gap(&mut self.output);
                let mut rule = Line::default();
                rule.append(&"─".repeat(self.width.min(24)), &dim());
                self.output.push(rule);
                push_gap(&mut self.output);
            }
            Event::FootnoteReference(label) => self.line.append(&format!("[{label}]"), &dim()),
            Event::TaskListMarker(checked) => {
                if let Some((marker, _)) = self.items.last_mut() {
                    *marker = if checked { "☑ " } else { "☐ " }.into();
                }
            }
            Event::Html(html) => {
                self.flush();
                for text in clean(&html).lines() {
                    self.line.append(text, &dim());
                    self.flush();
                }
            }
            Event::InlineHtml(html) => {
                let tag = html.trim_matches(['<', '>']).trim();
                let name = tag.trim_matches('/').trim().to_ascii_lowercase();
                let attribute = match name.as_str() {
                    "br" => {
                        self.flush();
                        None
                    }
                    "u" | "ins" => Some(Attribute::Underlined),
                    "b" | "strong" => Some(Attribute::Bold),
                    "i" | "em" => Some(Attribute::Italic),
                    "s" | "del" | "strike" => Some(Attribute::CrossedOut),
                    _ => None,
                };
                if let Some(attribute) = attribute {
                    if tag.starts_with('/') {
                        if let Some(index) =
                            self.html_styles.iter().rposition(|item| *item == attribute)
                        {
                            self.html_styles.remove(index);
                        }
                    } else {
                        self.html_styles.push(attribute);
                    }
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Heading(_) | TagEnd::BlockQuote(_) => {
                self.flush();
                self.styles.pop();
                if matches!(tag, TagEnd::BlockQuote(_)) {
                    self.quotes = self.quotes.saturating_sub(1);
                }
                push_gap(&mut self.output);
            }
            TagEnd::Paragraph => {
                self.flush_with_paragraphs(self.items.is_empty() && self.quotes == 0);
                push_gap(&mut self.output);
            }
            TagEnd::FootnoteDefinition => {
                self.flush();
                push_gap(&mut self.output);
            }
            TagEnd::CodeBlock => {
                if let Some((language, code)) = self.code.take() {
                    code_block(
                        &mut self.output,
                        &language,
                        &code,
                        self.width,
                        self.code_wrap,
                        self.palette,
                    );
                    push_gap(&mut self.output);
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    table.row.push(std::mem::take(&mut self.line));
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if tag == TagEnd::TableHead {
                    self.styles.pop();
                }
                if let Some(table) = &mut self.table {
                    table.rows.push(std::mem::take(&mut table.row));
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    table.render(&mut self.output, self.width, self.word_wrap);
                    push_gap(&mut self.output);
                }
            }
            TagEnd::List(_) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    push_gap(&mut self.output);
                }
            }
            TagEnd::Item => {
                self.flush();
                self.items.pop();
            }
            TagEnd::Strong
            | TagEnd::Emphasis
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Image => {
                self.styles.pop();
            }
            _ => {}
        }
    }
}

pub fn render(
    text: &str,
    width: usize,
    word_wrap: Wrap,
    code_wrap: Wrap,
    palette: tui_theme::Palette,
) -> Vec<Line> {
    let source = clean(&text.replace('\t', "    "));
    let mut renderer = Renderer {
        output: Vec::new(),
        palette,
        line: Line::default(),
        width: width.max(1),
        word_wrap,
        code_wrap,
        styles: Vec::new(),
        html_styles: Vec::new(),
        lists: Vec::new(),
        items: Vec::new(),
        quotes: 0,
        code: None,
        table: None,
    };
    for event in parser(&source) {
        renderer.event(event);
    }
    renderer.flush();
    if renderer
        .output
        .last()
        .is_some_and(|line| line.text.is_empty())
    {
        renderer.output.pop();
    }
    renderer.output
}
