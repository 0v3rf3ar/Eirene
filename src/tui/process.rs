//! A floating window for a background command. Sized and laid out like the
//! usage panel so both open as the same kind of bordered overlay: a heading
//! with the command and its state, then the output. The body stays anchored
//! to the newest line until the viewer scrolls up.
use super::wrap_notice;
use crate::process_menu;
use crate::terminal_cells::{fit, pair};
use crossterm::event::KeyCode;
use std::ops::Range;

type Line = (String, Vec<Range<usize>>);

pub(super) struct Panel {
    pub view: process_menu::View,
}

impl Panel {
    // Keep the usage panel's footprint so both read as the same kind of window.
    pub fn size(width: u16, height: u16) -> (usize, usize) {
        let w = usize::from(width.saturating_sub(4)).clamp(1, 68);
        let h = usize::from(height.saturating_sub(2)).clamp(2, 20);
        (w, h)
    }

    fn body(&self, width: usize) -> Vec<String> {
        let lines = self
            .view
            .output
            .lines()
            .flat_map(|line| wrap_notice(line, width))
            .collect::<Vec<_>>();
        if lines.is_empty() {
            vec!["  no output yet".into()]
        } else {
            lines
        }
    }

    /// True when the output needs more rows than the window shows.
    pub fn overflows(&self, width: u16, height: u16) -> bool {
        let (w, h) = Self::size(width, height);
        self.body(w).len() + 1 > h
    }

    /// Scroll keys move through the output. The view keeps the newest line
    /// anchored until the viewer scrolls up; S still stops the command.
    pub fn scroll(&mut self, key: KeyCode) {
        if key == KeyCode::Home {
            self.view.offset = self.view.output.lines().count();
        } else {
            self.view.key(key);
        }
    }

    pub fn layout(&self, width: u16, height: u16) -> Vec<Line> {
        let (w, h) = Self::size(width, height);
        let mut rows = vec![pair(&self.view.title, "S stop", w)];
        let lines = self.body(w);
        let room = h.saturating_sub(1);
        let start = lines.len().saturating_sub(room + self.view.offset);
        rows.extend(lines.iter().skip(start).take(room).map(|line| fit(line, w)));
        rows.into_iter()
            .enumerate()
            .map(|(index, line)| {
                let spans = if index == 0 {
                    let end = line.find("S stop").unwrap_or(line.len());
                    std::iter::once(0..line[..end].trim_end().len()).collect()
                } else {
                    Vec::new()
                };
                (line, spans)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{KeyCode, Palette, ReferencePopup};
    use super::*;

    fn popup(view: process_menu::View) -> ReferencePopup {
        ReferencePopup {
            heatmap: None,
            help: None,
            usage: None,
            sandbox: None,
            process: Some(Box::new(Panel { view })),
            memory: None,
            status: None,
            title: String::new(),
            body: String::new(),
            offset: 0,
            position: None,
            drag: None,
        }
    }

    fn sample(output: &str) -> ReferencePopup {
        let mut view = process_menu::View::open("native/view:sample").expect("view opens");
        view.output = output.into();
        view.title = "sleep 30 · running".into();
        popup(view)
    }

    #[test]
    fn process_window_matches_the_usage_footprint_and_never_breaks() {
        let popup = sample("");
        for w in [8, 18, 24, 32, 40, 44, 55, 61, 70, 80, 132] {
            for h in [6, 8, 10, 12, 15, 16, 19, 24, 40] {
                let overlay = popup.overlay(w, h, Palette::named("dracula"));
                assert!(
                    overlay.width <= w
                        && overlay.top as usize + overlay.body.len() + 2 <= h as usize,
                    "{w}x{h}"
                );
                for (line, spans) in overlay.body.iter().zip(&overlay.bold) {
                    assert!(
                        crate::terminal_cells::cells(line) + 4 <= overlay.width as usize,
                        "{line}"
                    );
                    let mut cursor = 0;
                    for span in spans {
                        assert!(span.start >= cursor && line.get(span.clone()).is_some());
                        cursor = span.end;
                    }
                }
            }
        }
    }

    #[test]
    fn long_output_stays_anchored_to_the_newest_line_until_scrolled() {
        let output = (0..200)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut popup = sample(&output);
        assert!(popup.overflows(80, 24));
        let overlay = popup.overlay(80, 24, Palette::named("dracula"));
        let last = overlay.body.last().expect("body has lines");
        assert!(last.contains("line 199"), "{last}");
        popup.scroll(KeyCode::Up, 80, 24);
        let overlay = popup.overlay(80, 24, Palette::named("dracula"));
        assert!(
            !overlay
                .body
                .last()
                .is_some_and(|line| line.contains("line 199"))
        );
        popup.scroll(KeyCode::End, 80, 24);
        let overlay = popup.overlay(80, 24, Palette::named("dracula"));
        assert!(
            overlay
                .body
                .last()
                .is_some_and(|line| line.contains("line 199"))
        );
    }

    #[test]
    fn short_output_does_not_scroll() {
        let mut popup = sample("only two lines\nsecond line");
        assert!(!popup.overflows(80, 24));
        popup.scroll(KeyCode::Down, 80, 24);
        let overlay = popup.overlay(80, 24, Palette::named("dracula"));
        assert!(overlay.scrollbar.is_none());
        assert!(overlay.body.len() <= 3);
    }

    #[test]
    fn output_arrives_live_and_the_window_tracks_the_newest_line() {
        use std::process::Command;
        use std::time::{Duration, Instant};
        #[cfg(unix)]
        let mut command = Command::new("sh");
        #[cfg(unix)]
        command
            .arg("-c")
            .arg("echo first; sleep 0.2; echo second; sleep 0.2; echo third");
        #[cfg(windows)]
        let mut command = Command::new(crate::sandbox::powershell_path().unwrap());
        #[cfg(windows)]
        command.args(["-NoProfile", "-NonInteractive", "-Command",
            "'first'; Start-Sleep -Milliseconds 200; 'second'; Start-Sleep -Milliseconds 200; 'third'"]);
        let id = process_menu::start(
            command,
            std::path::Path::new("/"),
            "live output",
            Duration::from_secs(30),
            false,
        )
        .expect("process starts");
        let mut popup =
            popup(process_menu::View::open(&format!("native/view:{id}")).expect("view opens"));
        // Opening polls once immediately; the last line cannot exist yet.
        let initial = popup
            .process
            .as_ref()
            .map_or("", |panel| panel.view.output.as_str())
            .to_owned();
        assert!(!initial.contains("third"), "{initial}");
        // The main loop keeps refreshing the open window while it is up.
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let arrived = popup.process.as_deref_mut().is_some_and(|panel| {
                panel.view.refresh();
                panel.view.output.contains("third")
            });
            if arrived || Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let output = popup
            .process
            .as_ref()
            .map_or("", |panel| panel.view.output.as_str())
            .to_owned();
        assert!(
            output.contains("first") && output.contains("second") && output.contains("third"),
            "{output}"
        );
        // The layout follows the refreshed view: the newest line sits last.
        let overlay = popup.overlay(80, 24, Palette::named("dracula"));
        let last = overlay.body.last().expect("body has lines");
        assert!(last.contains("third"), "{last}");
        assert!(
            overlay.body[0].contains("live output"),
            "{}",
            overlay.body[0]
        );
    }
}
