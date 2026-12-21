//! A fixed-height floating window for the notes kept about this project. Like
//! the usage panel it lays itself out from structured notes, never by wrapping
//! the plain list, so a long note can never push the frame apart. Rows carry
//! typed spans: each note's number and date paint in the theme accent and its
//! text in `Palette::panel_pair`'s second color, so the two parts of every row
//! read as two clearly different colors on any theme.

use super::sandbox::{Role, Row};
use super::wrap_notice;
use crate::memory::Note;
use crate::terminal_cells::{cells, fit};

pub(super) struct Panel {
    pub notes: Vec<Note>,
}

impl Panel {
    pub fn size(width: u16, height: u16) -> (usize, usize) {
        let w = usize::from(width.saturating_sub(4)).clamp(1, 68);
        let h = usize::from(height.saturating_sub(2)).clamp(2, 20);
        (w, h)
    }

    pub fn layout(&self, width: u16, height: u16) -> Vec<Row> {
        let (w, h) = Self::size(width, height);
        let mut title = String::from("Memory");
        match self.notes.len() {
            0 => {}
            1 => title.push_str(" · 1 note"),
            count => title.push_str(&format!(" · {count} notes")),
        }
        let title = fit(&title, w);
        let length = title.len();
        let mut rows = vec![Row {
            text: title,
            spans: vec![(0..length, Role::Title)],
        }];
        if self.notes.is_empty() {
            rows.push(Row {
                text: "no notes are kept about this project yet".into(),
                spans: Vec::new(),
            });
            rows.push(Row {
                text: "/memory add <text> keeps one".into(),
                spans: Vec::new(),
            });
            return rows;
        }
        let mut per_note: Vec<Vec<Row>> =
            self.notes.iter().map(|note| Self::note(note, w)).collect();
        let total: usize = per_note.iter().map(Vec::len).sum();
        // The newest notes stay in view; when they do not all fit, one line is
        // kept for the report of the older ones.
        let room = h.saturating_sub(1);
        let budget = if total <= room {
            room
        } else {
            room.saturating_sub(1)
        };
        let mut chosen: Vec<usize> = Vec::new();
        let mut used = 0;
        for index in (0..self.notes.len()).rev() {
            let lines = per_note[index].len();
            if used + lines > budget {
                continue;
            }
            used += lines;
            chosen.push(index);
        }
        if chosen.is_empty() {
            chosen.push(self.notes.len() - 1);
        }
        chosen.reverse();
        for &index in &chosen {
            rows.append(&mut per_note[index]);
        }
        if total > room {
            rows.push(Row {
                text: format!(
                    "({} older notes are not shown.)",
                    self.notes.len() - chosen.len()
                ),
                spans: Vec::new(),
            });
        }
        rows.truncate(h);
        // Clipping moves a line end into multi-byte characters; snap every span
        // back to a boundary so the renderer can slice it.
        rows.into_iter()
            .map(|row| {
                let text = fit(&row.text, w);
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

    // One note: its number and date lead the first line in the label color and
    // its text follows in the value color; wrapped continuations stay text.
    fn note(note: &Note, w: usize) -> Vec<Row> {
        let meta = format!("[{}] {}: ", note.id, note.date);
        let fragments = wrap_notice(&note.text, w.saturating_sub(cells(&meta)).max(1));
        let mut head = meta.clone();
        head.push_str(fragments.first().map_or("", String::as_str));
        let mut rows = vec![Row {
            text: head.clone(),
            spans: vec![
                (0..meta.len().min(head.len()), Role::Label),
                (meta.len()..head.len(), Role::Value),
            ],
        }];
        rows.extend(fragments.iter().skip(1).map(|fragment| Row {
            text: fragment.clone(),
            spans: vec![(0..fragment.len(), Role::Value)],
        }));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui_theme::Palette;

    fn note(id: u64, date: &str, text: &str) -> Note {
        Note {
            id,
            date: date.to_owned(),
            text: text.to_owned(),
        }
    }

    #[test]
    fn meta_and_text_keep_distinct_spans_and_the_window_always_fits() {
        let panel = Panel {
            notes: vec![
                note(2, "2026-01-01", "Python-format note"),
                note(4, "2026-01-02", &"a much longer memory ".repeat(30)),
            ],
        };
        for (w, h) in [(80, 24), (54, 16), (40, 12), (32, 10), (8, 6)] {
            let (inner, height) = Panel::size(w, h);
            let rows = panel.layout(w, h);
            assert!(rows.len() <= height, "too many rows at {w}x{h}");
            for row in &rows {
                assert!(cells(&row.text) <= inner, "row too wide at {w}x{h}");
                let mut cursor = 0;
                for (span, _) in &row.spans {
                    assert!(span.start >= cursor && row.text.get(span.clone()).is_some());
                    cursor = span.end;
                }
            }
        }
        let rows = panel.layout(80, 24);
        let head = rows
            .iter()
            .find(|row| row.text.starts_with("[2] "))
            .expect("the short note keeps its row");
        let meta = "[2] 2026-01-01: ";
        assert_eq!(head.spans.len(), 2);
        assert_eq!(head.spans[0].0, 0..meta.len());
        assert!(matches!(head.spans[0].1, Role::Label));
        assert_eq!(head.spans[1].0, meta.len()..head.text.len());
        assert!(matches!(head.spans[1].1, Role::Value));
        assert!(head.text.ends_with("Python-format note"));
    }

    #[test]
    fn older_notes_are_reported_when_they_do_not_fit() {
        let panel = Panel {
            notes: (0..50)
                .map(|id| note(id, "2026-01-01", &format!("memory {id}")))
                .collect(),
        };
        let (inner, height) = Panel::size(80, 24);
        let rows = panel.layout(80, 24);
        assert!(rows.len() <= height);
        assert!(rows[0].text.starts_with("Memory · 50 notes"));
        let last = rows.last().expect("rows are not empty");
        assert!(last.text.contains("older notes are not shown"));
        assert!(cells(&last.text) <= inner);
        // The newest note stays in view above the report.
        assert!(rows.iter().any(|row| row.text.starts_with("[49] ")));
        assert!(!rows.iter().any(|row| row.text.starts_with("[0] ")));
    }

    #[test]
    fn the_empty_window_says_how_to_keep_a_note() {
        let panel = Panel { notes: vec![] };
        let rows = panel.layout(80, 24);
        assert!(rows.iter().any(|row| row.text == "Memory"));
        assert!(
            rows.iter()
                .any(|row| row.text == "no notes are kept about this project yet")
        );
        assert!(
            rows.iter()
                .any(|row| row.text == "/memory add <text> keeps one")
        );
        let overlay = super::super::ReferencePopup {
            heatmap: None,
            help: None,
            usage: None,
            sandbox: None,
            process: None,
            memory: Some(Box::new(panel)),
            status: None,
            title: "Memory".into(),
            body: String::new(),
            offset: 0,
            position: None,
            drag: None,
        }
        .overlay(80, 24, Palette::named("dracula"));
        assert!(!overlay.body.is_empty());
    }
}
