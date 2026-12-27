use serde_json::Value;
use std::ops::Range;

#[derive(Default)]
pub struct Draft {
    pub text: String,
    pub files: Vec<Value>,
}

impl Draft {
    pub fn with_attachments(caption: &str, files: Vec<Value>) -> Self {
        let mut input = Composer::default();
        if !caption.trim().is_empty() {
            input.insert(caption.chars());
            if !caption.ends_with(char::is_whitespace) {
                input.insert([' ']);
            }
        }
        for file in files {
            input.attach(file);
        }
        input.take_draft()
    }
}

enum Token {
    Paste(String),
    File(Value),
}

#[derive(Default)]
pub struct Composer {
    chars: Vec<char>,
    cursor: usize,
    anchor: Option<usize>,
    vertical_column: Option<usize>,
    tokens: Vec<(String, Token)>,
    recent: Vec<String>,
    position: usize,
    pending: String,
}

// Only the editable text and selection change when inserting spaces.
pub struct SpaceDraft {
    chars: Vec<char>,
    cursor: usize,
    anchor: Option<usize>,
    vertical_column: Option<usize>,
}

impl Composer {
    pub fn space_draft(&self) -> SpaceDraft {
        SpaceDraft {
            chars: self.chars.clone(),
            cursor: self.cursor,
            anchor: self.anchor,
            vertical_column: self.vertical_column,
        }
    }

    pub fn restore_spaces(&mut self, draft: SpaceDraft) {
        self.chars = draft.chars;
        self.cursor = draft.cursor;
        self.anchor = draft.anchor;
        self.vertical_column = draft.vertical_column;
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn paste(&mut self, text: String) {
        let lines = text.bytes().filter(|byte| *byte == b'\n').count() + 1;
        let chars = text.chars().count();
        if lines >= 4 || chars >= 240 {
            let label = if lines > 1 {
                format!("pasted {lines} lines")
            } else {
                format!("pasted {chars} chars")
            };
            self.token(label, Token::Paste(text));
        } else {
            self.insert(text.chars());
        }
    }

    pub fn attach(&mut self, item: Value) {
        let name = item["name"].as_str().unwrap_or("attachment");
        let name = crate::aside_markup::clean(name).replace('\n', " ");
        self.token(name, Token::File(item));
    }

    pub fn file_count(&self) -> usize {
        let text: String = self.chars.iter().collect();
        self.tokens
            .iter()
            .filter(|(label, token)| matches!(token, Token::File(_)) && text.contains(label))
            .count()
    }

    pub fn image_labels(&self) -> impl Iterator<Item = &str> {
        self.tokens.iter().filter_map(|(label, token)| {
            let Token::File(file) = token else {
                return None;
            };
            file["mime_type"]
                .as_str()?
                .starts_with("image/")
                .then_some(label.as_str())
        })
    }

    pub fn image_ids(&self) -> Vec<String> {
        if self.tokens.is_empty() {
            return Vec::new();
        }
        let text: String = self.chars.iter().collect();
        self.tokens
            .iter()
            .filter_map(|(label, token)| {
                let Token::File(file) = token else {
                    return None;
                };
                (text.contains(label) && file["mime_type"].as_str()?.starts_with("image/"))
                    .then(|| file["id"].as_str().map(str::to_owned))
                    .flatten()
            })
            .collect()
    }

    fn token(&mut self, label: String, item: Token) {
        let text: String = self.chars.iter().collect();
        let mut token = format!("[{label}]");
        let mut suffix = 2;
        while text.contains(&token) || self.tokens.iter().any(|(label, _)| *label == token) {
            token = format!("[{label} ({suffix})]");
            suffix += 1;
        }
        self.insert(token.chars());
        self.tokens.push((token, item));
    }

    pub fn range(&self) -> Option<Range<usize>> {
        let anchor = self.anchor?;
        (anchor != self.cursor).then(|| anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    pub fn selected_text(&self) -> Option<String> {
        let text: String = self.chars[self.range()?].iter().collect();
        Some(self.expand(&text).text)
    }

    fn next_token(&self, text: &str) -> Option<(usize, &str, &Token)> {
        self.tokens
            .iter()
            .filter_map(|(label, token)| text.find(label).map(|at| (at, label.as_str(), token)))
            .min_by_key(|(at, _, _)| *at)
    }

    fn expand(&self, text: &str) -> Draft {
        let mut draft = Draft::default();
        let mut rest = text;
        while let Some((at, label, token)) = self.next_token(rest) {
            draft.text.push_str(&rest[..at]);
            match token {
                Token::Paste(body) => draft.text.push_str(body),
                Token::File(item) => {
                    let mut item = item.clone();
                    item["token"] = serde_json::json!(label);
                    draft.files.push(item);
                    draft.text.push_str(label);
                }
            }
            rest = &rest[at + label.len()..];
        }
        draft.text.push_str(rest);
        draft
    }

    // Rendering uses character offsets, but an active label has only two
    // legal caret positions. Plain text in brackets stays editable.
    fn token_interior(&self, index: usize) -> Option<Range<usize>> {
        if self.tokens.is_empty() || index == 0 || index >= self.chars.len() {
            return None;
        }
        let text: String = self.chars.iter().collect();
        let mut rest = text.as_str();
        let mut offset = 0;
        while let Some((at, label, _)) = self.next_token(rest) {
            let start = offset + rest[..at].chars().count();
            if index <= start {
                break;
            }
            offset = start + label.chars().count();
            if index < offset {
                return Some(start..offset);
            }
            rest = &rest[at + label.len()..];
        }
        None
    }

    fn nearest_boundary(&self, index: usize) -> usize {
        self.token_interior(index).map_or(index, |span| {
            if index - span.start < span.end - index {
                span.start
            } else {
                span.end
            }
        })
    }

    fn replace(&mut self, mut range: Range<usize>, input: impl IntoIterator<Item = char>) {
        if let Some(span) = self.token_interior(range.start) {
            range.start = span.start;
        }
        if let Some(span) = self.token_interior(range.end) {
            range.end = span.end;
        }
        self.cursor = range.start;
        self.anchor = None;
        self.vertical_column = None;
        let chars = input
            .into_iter()
            .flat_map(|ch| {
                if ch == '\t' {
                    [Some(' '); 4]
                } else {
                    [Some(ch), None, None, None]
                }
            })
            .flatten()
            .filter(|ch| *ch == '\n' || !ch.is_control());
        self.chars
            .splice(range, chars.inspect(|_| self.cursor += 1));
    }

    pub fn insert(&mut self, input: impl IntoIterator<Item = char>) {
        self.replace(self.range().unwrap_or(self.cursor..self.cursor), input);
    }

    pub fn dictate(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let range = self.range().unwrap_or(self.cursor..self.cursor);
        let before = self.chars[..range.start]
            .last()
            .is_some_and(|c| !c.is_whitespace());
        let after = self
            .chars
            .get(range.end)
            .is_some_and(|c| c.is_alphanumeric());
        self.insert(
            before
                .then_some(' ')
                .into_iter()
                .chain(text.chars())
                .chain(after.then_some(' ')),
        );
    }

    // Render an ephemeral draft. Its selection marks provisional text for the
    // renderer, leaving the real draft, attachments and selection untouched.
    pub fn voice_preview(&self, text: &str) -> Self {
        let mut view = Self {
            chars: self.chars.clone(),
            cursor: self.cursor,
            anchor: self.anchor,
            ..Self::default()
        };
        let end = self.range().map_or(self.cursor, |r| r.end);
        let suffix = self.chars.get(end).is_some_and(|c| c.is_alphanumeric());
        view.dictate(text);
        if suffix && !text.is_empty() {
            view.cursor -= 1;
        }
        view.anchor = Some(view.cursor.saturating_sub(text.chars().count()));
        view
    }

    pub fn newline_after_backslash(&mut self) -> bool {
        if self.range().is_some() || self.cursor == 0 || self.chars[self.cursor - 1] != '\\' {
            return false;
        }
        self.replace(self.cursor - 1..self.cursor, ['\n']);
        true
    }

    pub fn clear_selection(&mut self) -> bool {
        self.anchor.take().is_some()
    }

    fn move_to(&mut self, cursor: usize, selecting: bool) {
        if selecting {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = self.token_interior(cursor).map_or(cursor, |span| {
            if cursor < self.cursor {
                span.start
            } else {
                span.end
            }
        });
        self.vertical_column = None;
    }

    pub fn left(&mut self) {
        self.horizontal(-1, false, false);
    }

    pub fn right(&mut self) {
        self.horizontal(1, false, false);
    }

    pub fn horizontal(&mut self, delta: isize, selecting: bool, word: bool) {
        let target = if !selecting && let Some(range) = self.range() {
            if delta < 0 { range.start } else { range.end }
        } else if word {
            self.word_boundary(delta)
        } else {
            self.cursor
                .saturating_add_signed(delta)
                .min(self.chars.len())
        };
        self.move_to(target, selecting);
    }

    fn word_boundary(&self, delta: isize) -> usize {
        let mut at = self.cursor;
        if delta < 0 {
            while at > 0 && !self.chars[at - 1].is_alphanumeric() {
                at -= 1;
            }
            while at > 0 && self.chars[at - 1].is_alphanumeric() {
                at -= 1;
            }
        } else {
            while at < self.chars.len() && self.chars[at].is_alphanumeric() {
                at += 1;
            }
            while at < self.chars.len() && !self.chars[at].is_alphanumeric() {
                at += 1;
            }
        }
        at
    }

    pub fn backspace(&mut self) {
        self.erase(-1, false);
    }

    pub fn delete(&mut self) {
        self.erase(1, false);
    }

    pub fn erase(&mut self, delta: isize, word: bool) {
        let range = self.range().unwrap_or_else(|| {
            let target = if word {
                self.word_boundary(delta)
            } else {
                self.cursor
                    .saturating_add_signed(delta)
                    .min(self.chars.len())
            };
            target.min(self.cursor)..target.max(self.cursor)
        });
        if !range.is_empty() {
            self.replace(range, []);
        }
    }
    fn line_start(&self) -> usize {
        self.chars[..self.cursor]
            .iter()
            .rposition(|ch| *ch == '\n')
            .map_or(0, |index| index + 1)
    }

    fn line_end(&self) -> usize {
        self.chars[self.cursor..]
            .iter()
            .position(|ch| *ch == '\n')
            .map_or(self.chars.len(), |offset| self.cursor + offset)
    }

    pub fn home(&mut self) {
        self.line_edge(false, false);
    }

    pub fn end(&mut self) {
        self.line_edge(true, false);
    }

    pub fn line_edge(&mut self, end: bool, selecting: bool) {
        self.move_to(
            if end {
                self.line_end()
            } else {
                self.line_start()
            },
            selecting,
        );
    }

    pub fn select_line(&mut self) {
        self.anchor = Some(self.line_start());
        self.cursor = self.line_end();
        self.vertical_column = None;
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.chars.len();
        self.vertical_column = None;
    }

    fn position_on_row(&self, width: usize, row: usize, column: usize) -> Option<usize> {
        self.positions(width)
            .enumerate()
            .skip_while(|(_, (at, _))| *at < row)
            .take_while(|(_, (at, col))| *at == row && *col <= column)
            .last()
            .map(|(index, _)| index)
    }

    pub fn point_at(&self, width: usize, first: usize, row: usize, column: usize) -> usize {
        if let Some((display, marker)) = self.shell_display() {
            // The hidden marker shifts every visible position by one.
            let point = display.point_at(width, first, row, column);
            return self.nearest_boundary(usize::from(point >= marker) + point);
        }
        self.nearest_boundary(
            self.position_on_row(width, first + row, column)
                .unwrap_or(self.chars.len()),
        )
    }

    pub fn move_mouse(&mut self, index: usize, selecting: bool) {
        self.move_to(
            self.nearest_boundary(index.min(self.chars.len())),
            selecting,
        );
    }

    pub fn vertical(&mut self, width: usize, delta: isize, selecting: bool) -> bool {
        let (row, column) = self
            .positions(width)
            .nth(self.cursor)
            .expect("cursor in draft");
        let goal = self.vertical_column.unwrap_or(column);
        if let Some(target) = row
            .checked_add_signed(delta)
            .and_then(|row| self.position_on_row(width, row, goal))
        {
            self.move_to(target, selecting);
            self.vertical_column = Some(goal);
            false
        } else if selecting {
            self.move_to(if delta < 0 { 0 } else { self.chars.len() }, true);
            false
        } else {
            self.clear_selection();
            self.recall(delta.signum())
        }
    }

    pub fn move_vertical(&mut self, width: usize, delta: isize) -> bool {
        self.vertical(width, delta, false)
    }

    pub fn seed_history(&mut self, inputs: impl IntoIterator<Item = String>) {
        self.recent = inputs
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .collect();
        self.position = self.recent.len();
        self.pending.clear();
    }

    pub fn remember(&mut self, text: &str) {
        let text = text.trim();
        let sensitive = text
            .split_once(char::is_whitespace)
            .is_some_and(|(command, _)| command.eq_ignore_ascii_case("/search-api"));
        if !text.is_empty() && !sensitive {
            self.recent.push(text.to_owned());
        }
        self.position = self.recent.len();
        self.pending.clear();
    }

    fn recall(&mut self, delta: isize) -> bool {
        let Some(position) = self
            .position
            .checked_add_signed(delta)
            .filter(|index| *index <= self.recent.len())
        else {
            return false;
        };
        if self.position == self.recent.len() {
            self.pending = self.chars.iter().collect();
        }
        let input = self.recent.get(position).unwrap_or(&self.pending);
        self.chars = input.chars().collect();
        self.cursor = self.chars.len();
        self.anchor = None;
        self.vertical_column = None;
        self.position = position;
        true
    }

    pub fn subcommand_prefix(&self, command: &str) -> Option<String> {
        if !self.starts_with_command(command) || self.file_count() != 0 {
            return None;
        }
        let rest = &self.chars[command.chars().count() + 1..];
        (!rest.iter().any(|ch| ch.is_whitespace())).then(|| rest.iter().collect())
    }

    pub fn slash_prefix(&self) -> Option<String> {
        let (first, rest) = self.chars.split_first()?;
        if *first != '/' || rest.iter().any(|ch| ch.is_whitespace()) {
            return None;
        }
        Some(rest.iter().flat_map(|ch| ch.to_lowercase()).collect())
    }

    pub fn is_shell(&self) -> bool {
        self.chars.iter().find(|ch| !ch.is_whitespace()) == Some(&'!')
    }

    pub fn leave_shell(&mut self) {
        if let Some(index) = self.chars.iter().position(|ch| !ch.is_whitespace()) {
            self.chars.remove(index);
            self.cursor -= usize::from(self.cursor > index);
            self.anchor = None;
            self.vertical_column = None;
        }
    }

    /// The index of the leading "!" mode marker in shell mode. The marker
    /// switches modes without being part of the text, so every view hides it
    /// while the state still carries it.
    fn shell_marker(&self) -> Option<usize> {
        if !self.is_shell() {
            return None;
        }
        self.chars.iter().position(|ch| !ch.is_whitespace())
    }

    /// A render copy without the hidden "!" marker, plus the marker index so
    /// points can map back onto the real text.
    fn shell_display(&self) -> Option<(Self, usize)> {
        let marker = self.shell_marker()?;
        let mut chars = self.chars.clone();
        chars.remove(marker);
        Some((
            Self {
                chars,
                cursor: if self.cursor > marker {
                    self.cursor - 1
                } else {
                    self.cursor
                },
                anchor: self
                    .anchor
                    .map(|anchor| if anchor > marker { anchor - 1 } else { anchor }),
                ..Self::default()
            },
            marker,
        ))
    }

    pub fn is_plain_prompt(&self) -> bool {
        self.chars
            .iter()
            .find(|ch| !ch.is_whitespace())
            .is_some_and(|ch| !matches!(ch, '/' | '!'))
    }

    pub fn is_command(&self, command: &str) -> bool {
        let text: String = self.chars.iter().collect();
        text.trim() == command
    }

    pub fn starts_with_command(&self, command: &str) -> bool {
        let mut input = self.chars.iter().copied();
        command.chars().all(|ch| input.next() == Some(ch)) && input.next() == Some(' ')
    }

    pub fn take(&mut self) -> String {
        self.take_draft().text
    }

    pub fn restore_prompt(&mut self, draft: Draft) {
        // Keep anything typed while the provider was stopping.
        self.cursor = 0;
        self.anchor = None;
        if !self.is_empty() {
            self.insert(['\n']);
            self.cursor = 0;
        }
        let mut rest = draft.text.as_str();
        for file in draft.files {
            if let Some(label) = file["token"].as_str()
                && let Some((before, after)) = rest.split_once(label)
            {
                self.insert(before.chars());
                self.attach(file);
                rest = after;
            }
        }
        self.insert(rest.chars());
    }

    pub fn take_draft(&mut self) -> Draft {
        let text: String = self.chars.drain(..).collect();
        let draft = self.expand(&text);
        self.tokens.clear();
        self.cursor = 0;
        self.anchor = None;
        self.vertical_column = None;
        draft
    }

    pub fn viewport_start(&self, width: usize, rows: usize) -> usize {
        if let Some((display, _)) = self.shell_display() {
            return display.viewport_start(width, rows);
        }
        let (row, _) = self
            .positions(width)
            .nth(self.cursor)
            .expect("cursor in draft");
        row.saturating_add(1).saturating_sub(rows)
    }

    pub fn selected_bytes(
        &self,
        width: usize,
        first: usize,
        rows: usize,
    ) -> Vec<Option<Range<usize>>> {
        if let Some((display, _)) = self.shell_display() {
            return display.selected_bytes(width, first, rows);
        }
        let Some(range) = self.range() else {
            return Vec::new();
        };
        let mut selected: Vec<Option<Range<usize>>> = vec![None; rows];
        let mut row_offsets = vec![0; rows];
        for (index, (row, _)) in self.positions(width).enumerate() {
            let Some(ch) = self.chars.get(index).filter(|ch| **ch != '\n') else {
                continue;
            };
            let Some(line) = row.checked_sub(first).filter(|line| *line < rows) else {
                continue;
            };
            let start = row_offsets[line];
            row_offsets[line] += ch.len_utf8();
            if range.contains(&index) {
                let piece = selected[line].get_or_insert(start..start);
                piece.end = row_offsets[line];
            }
        }
        selected
    }

    fn positions(&self, width: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        let (mut row, mut column) = (0, 0);
        self.chars
            .iter()
            .copied()
            .map(Some)
            .chain([None])
            .enumerate()
            .map(move |(index, next)| {
                let starts_word = next.is_some_and(|ch| !ch.is_whitespace())
                    && index
                        .checked_sub(1)
                        .is_none_or(|prior| self.chars[prior].is_whitespace());
                let word_cells = if starts_word && column > 0 {
                    self.chars[index..]
                        .iter()
                        .take_while(|ch| !ch.is_whitespace())
                        .map(|&ch| crate::terminal_cells::width(ch))
                        .sum()
                } else {
                    0
                };
                if word_cells > width.saturating_sub(column) {
                    row += 1;
                    column = 0;
                }
                let cells = next.map_or(1, crate::terminal_cells::width);
                if column > 0 && column + cells > width && next != Some('\n') {
                    row += 1;
                    column = 0;
                }
                let position = (row, column);
                if next == Some('\n') {
                    row += 1;
                    column = 0;
                } else {
                    column += cells;
                }
                position
            })
    }

    pub fn masked_visible(&self, width: usize, max_rows: usize) -> (Vec<String>, usize, usize) {
        let masked = Self {
            chars: self.chars.iter().map(|_| '•').collect(),
            cursor: self.cursor,
            ..Self::default()
        };
        masked.visible(width, max_rows)
    }

    pub fn visible(&self, width: usize, max_rows: usize) -> (Vec<String>, usize, usize) {
        if let Some((display, _)) = self.shell_display() {
            return display.visible(width, max_rows);
        }
        let mut lines = Vec::new();
        let (mut caret_row, mut caret_column) = (0, 0);
        for (index, (row, column)) in self.positions(width).enumerate() {
            if row == lines.len() {
                lines.push(String::new());
            }
            if index == self.cursor {
                (caret_row, caret_column) = (row, column);
            }
            if let Some(ch) = self.chars.get(index).copied().filter(|ch| *ch != '\n') {
                lines[row].push(ch);
            }
        }
        let first = caret_row.saturating_add(1).saturating_sub(max_rows);
        let visible = lines.into_iter().skip(first).take(max_rows).collect();
        (visible, caret_row - first, caret_column)
    }
}

#[cfg(test)]
mod tests {
    use super::Composer;

    #[test]
    fn upload_keeps_the_file_and_its_label_with_or_without_a_caption() {
        for (caption, expected) in [
            ("", "[filename.jpg]"),
            ("   ", "[filename.jpg]"),
            ("Describe this", "Describe this [filename.jpg]"),
        ] {
            let file =
                serde_json::json!({"id":"abc", "name":"filename.jpg", "mime_type":"image/jpeg"});
            let draft = super::Draft::with_attachments(caption, vec![file]);
            assert_eq!(draft.text, expected);
            assert_eq!(draft.files.len(), 1);
            assert_eq!(draft.files[0]["id"], "abc");
            assert_eq!(draft.files[0]["token"], "[filename.jpg]");
        }
    }

    #[test]
    fn recall_restores_attachments_and_preserves_new_typing() {
        let mut input = Composer::default();
        input.insert("inspect ".chars());
        input.attach(serde_json::json!({"name":"file", "id":"first"}));
        let draft = input.take_draft();
        input.attach(serde_json::json!({"name":"file", "id":"second"}));
        input.restore_prompt(draft);
        input.insert(" please".chars());
        let edited = input.take_draft();
        assert_eq!(edited.text, "inspect [file (2)] please\n[file]");
        assert_eq!(edited.files[0]["id"], "first");
        assert_eq!(edited.files[1]["id"], "second");
    }

    #[test]
    fn shell_mode_hides_the_marker_and_keeps_views_aligned() {
        let mut input = Composer::default();
        input.insert("!".chars());
        assert!(input.is_shell());
        // The marker never appears in the rendered text.
        assert_eq!(input.visible(40, 10), (vec![String::new()], 0, 0));
        input.insert("ls".chars());
        assert_eq!(input.visible(40, 10), (vec!["ls".to_owned()], 0, 2));
        // A click maps back onto the real text, past the hidden marker.
        assert_eq!(input.point_at(40, 0, 0, 0), 1);
        assert_eq!(input.point_at(40, 0, 0, 1), 2);
        assert_eq!(input.point_at(40, 0, 0, 9), 3);
        // Leading whitespace does not shift the hidden marker.
        let mut spaced = Composer::default();
        spaced.insert(" !cmd".chars());
        assert!(spaced.is_shell());
        assert_eq!(spaced.visible(40, 10).0, vec![" cmd".to_owned()]);
        // Backspace still erases the mode marker when the text is empty.
        let mut marker = Composer::default();
        marker.insert("!".chars());
        marker.backspace();
        assert!(!marker.is_shell() && marker.is_empty());
    }

    #[test]
    fn excludes_inline_search_api_keys_from_prompt_history() {
        let mut composer = Composer::default();
        composer.remember("/search-api");
        composer.remember("/search-api tvly-test-first");
        composer.remember("/SEARCH-API\ttvly-test-second");
        composer.remember("/search-api\ntvly-test-third");
        assert_eq!(composer.recent, ["/search-api"]);
    }

    #[test]
    fn traverses_wrapped_rows_before_recalling_a_prompt() {
        let mut input = Composer::default();
        input.remember("old");
        input.insert("abcdefgh".chars());
        assert_eq!(input.visible(5, 2).1, 1);
        assert!(!input.move_vertical(5, -1));
        assert_eq!(
            input.visible(5, 2),
            (vec!["abcde".into(), "fgh".into()], 0, 3)
        );
        assert!(input.move_vertical(5, -1));
        assert_eq!(input.visible(5, 2).0[0], "old");
        assert!(input.move_vertical(5, 1));
        assert_eq!(input.take(), "abcdefgh");
    }

    #[test]
    fn moves_a_word_to_the_next_visual_row() {
        let mut input = Composer::default();
        input.insert("abc def".chars());
        assert_eq!(
            input.visible(5, 2),
            (vec!["abc ".into(), "def".into()], 1, 3)
        );
        assert!(!input.move_vertical(5, -1));
        assert_eq!(input.visible(5, 2).1, 0);
    }

    #[test]
    fn wraps_wide_characters_without_splitting_combining_marks() {
        let _locale = crate::terminal_cells::Utf8Locale::enter().unwrap();
        let mut input = Composer::default();
        input.insert("ab界e\u{0301}".chars());
        assert_eq!(
            input.visible(3, 3),
            (vec!["ab".into(), "界e\u{0301}".into(), "".into()], 2, 0)
        );
        input.left();
        input.left();
        assert_eq!(input.visible(3, 3).2, 2);
    }

    #[test]
    fn folds_large_pastes_and_deletes_the_label_as_a_unit() {
        let mut input = Composer::default();
        let body = "first\nsecond\nthird\nfourth".to_owned();
        input.insert("before ".chars());
        input.paste(body.clone());
        assert_eq!(input.visible(80, 2).0, ["before [pasted 4 lines]"]);
        input.select_all();
        assert_eq!(
            input.selected_text().as_deref(),
            Some("before first\nsecond\nthird\nfourth")
        );
        assert_eq!(input.take_draft().text, format!("before {body}"));

        input.paste(body);
        input.left();
        assert_eq!(input.cursor, 0);
        input.delete();
        assert!(input.is_empty());
    }

    #[test]
    fn paste_and_photo_are_single_keyboard_stops() {
        let mut input = Composer::default();
        input.insert("é".chars());
        let body = "one\ntwo\nthree\nfour";
        input.paste(body.into());
        let middle = input.cursor;
        input.attach(serde_json::json!({"name":"写真 1.png","mime_type":"image/png"}));
        let end = input.cursor;
        input.left();
        assert_eq!(input.cursor, middle);
        input.left();
        assert_eq!(input.cursor, 1);
        input.horizontal(1, true, false);
        assert_eq!(input.selected_text().as_deref(), Some(body));
        input.right();
        input.right();
        assert_eq!(input.cursor, end);
        input.horizontal(-1, false, true);
        assert_eq!(input.cursor, middle);
        input.insert("!".chars());
        input.delete();
        assert_eq!(input.file_count(), 0);
        assert_eq!(input.take(), format!("é{body}!"));
    }

    #[test]
    fn mouse_and_vertical_motion_skip_label_interiors() {
        let mut input = Composer::default();
        input.insert("abc\n".chars());
        input.attach(serde_json::json!({"name":"photo.png"}));
        let end = input.cursor;
        assert_eq!(input.point_at(80, 0, 1, 2), 4);
        assert_eq!(input.point_at(80, 0, 1, 9), end);
        input.move_mouse(5, false);
        input.move_mouse(end - 1, true);
        assert_eq!(input.range(), Some(4..end));
        input.move_mouse(3, false);
        input.move_vertical(80, 1);
        assert_eq!(input.cursor, end);
        input.move_vertical(4, -1);
        assert_eq!(input.cursor, 4);
        input.move_vertical(4, 1);
        assert_eq!(input.cursor, end);
        input.backspace();
        assert_eq!(input.take(), "abc\n");
        input.insert("[photo.png]".chars());
        input.left();
        assert_eq!(input.cursor, 10);
    }

    #[test]
    fn backslash_continuation_and_shift_motion_preserve_the_draft() {
        let mut input = Composer::default();
        input.insert("first\\".chars());
        assert!(input.newline_after_backslash());
        input.insert("second".chars());
        input.vertical(80, -1, false);
        input.line_edge(false, false);
        input.vertical(80, 1, true);
        assert_eq!(input.selected_text().as_deref(), Some("first\n"));
        input.insert("new\n".chars());
        assert_eq!(input.take(), "new\nsecond");
    }

    #[test]
    fn edits_multiline_text_and_keeps_the_cursor_visible() {
        let mut input = Composer::default();
        input.insert("firxt\nnext".chars());
        input.move_vertical(20, -1);
        input.left();
        input.delete();
        input.insert(['s']);
        let (rows, row, column) = input.visible(20, 1);
        assert_eq!((rows, row, column), (vec!["first".into()], 0, 4));
        input.move_vertical(20, 1);
        input.end();
        input.insert(['!']);
        assert_eq!(input.take(), "first\nnext!");
        assert_eq!(input.visible(20, 2), (vec![String::new()], 0, 0));
    }
}
