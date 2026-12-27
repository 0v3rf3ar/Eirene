//! Offline Mermaid rendering. Up to two bounded jobs run at a time, outside the UI thread.
use crate::aside_markup::clean;
use crate::tui_image_preview::Thumbnail;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

pub const WORKER: &str = concat!(
    "/* beautiful-mermaid 0.1.3\n",
    include_str!("../vendor/beautiful-mermaid/LICENSE"),
    "\nDagre and Graphlib\n",
    include_str!("../vendor/beautiful-mermaid/LICENSE-dagre"),
    "*/\n",
    include_str!("../vendor/beautiful-mermaid/renderer.js"),
    "\n",
    include_str!("mermaid_charts.js"),
    "\n",
    include_str!("mermaid.js"),
    "\n"
);

#[derive(Default)]
pub struct Diagram {
    pub text: String,
    compact: String,
    pub image: Option<Arc<Thumbnail>>,
}

impl Diagram {
    // Select a complete layout first. If even the compact one is too wide,
    // split all rows at the same cell columns rather than wrapping connectors.
    fn ascii(&self, width: usize) -> Option<Arc<str>> {
        use crate::terminal_cells::cells;
        let mut layouts = [self.text.as_str(), self.compact.as_str()]
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .map(|s| (s, s.lines().map(cells).max().unwrap_or(0)));
        let (mut text, mut widest) = layouts.next()?;
        if widest > width
            && let Some((compact, span)) = layouts.next()
            && span < widest
        {
            text = compact;
            widest = span;
        }
        if widest <= width {
            return Some(text.into());
        }
        let count = widest.div_ceil(width);
        let mut panels = vec![String::new(); count];
        for line in text.lines() {
            let mut cell = 0;
            let mut previous = 0;
            for c in line.chars() {
                let w = crate::terminal_cells::width(c);
                let index = if w == 0 {
                    previous
                } else {
                    (cell + w - 1) / width
                };
                panels[index].push(c);
                previous = index;
                cell += w;
            }
            for panel in &mut panels {
                panel.push('\n');
            }
        }
        let mut result = String::new();
        for (i, panel) in panels.iter().enumerate() {
            result.push_str(&format!("[{}/{}]\n", i + 1, panels.len()));
            result.push_str(panel.trim_start_matches('\n').trim_end());
            result.push_str("\n\n");
        }
        Some(result.trim_end().into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Graphic,
    Text,
    Source,
}

#[derive(Clone, PartialEq)]
pub struct Block {
    pub key: (usize, usize),
    pub source: Arc<str>,
    pub image: Option<Arc<crate::tui_image_preview::ImagePlacement>>,
    pub text: Option<Arc<str>>,
    graphics: bool,
    pub selected: Option<View>,
    pub label: &'static str,
}

impl Block {
    pub fn choices(&self) -> impl Iterator<Item = (&str, View)> {
        let single = if self.label == "[Preview]" {
            View::Text
        } else {
            View::Source
        };
        self.label[1..self.label.len() - 1]
            .split(" | ")
            .zip(if self.graphics {
                [View::Graphic, View::Text, View::Source]
            } else {
                [single; 3]
            })
    }

    pub fn view_at(&self, column: usize) -> Option<View> {
        let mut start = 1;
        for (name, view) in self.choices() {
            let end = start + name.len();
            if column < end + 1 {
                return Some(view);
            }
            start = end + 3;
            if column == end + 1 {
                return None;
            }
        }
        None
    }
}

pub struct Diagrams {
    available: bool,
    graphics: bool,
    open: HashMap<(usize, usize), (Arc<str>, View)>,
    cache: HashMap<Arc<str>, Diagram>,
    pending: HashMap<Arc<str>, mpsc::Receiver<Diagram>>,
}

impl Default for Diagrams {
    fn default() -> Self {
        Self {
            available: executable("node").is_some(),
            graphics: std::env::var("EIRENE_MERMAID").as_deref() != Ok("text")
                && executable("rsvg-convert").is_some(),
            open: HashMap::new(),
            cache: HashMap::new(),
            pending: HashMap::new(),
        }
    }
}

impl Diagrams {
    pub fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn poll(&mut self) -> bool {
        let count = self.pending.len();
        self.pending.retain(|source, receiver| {
            let result = match receiver.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return true,
                other => other.unwrap_or_default(),
            };
            self.cache.insert(source.clone(), result);
            false
        });
        count != self.pending.len()
    }

    pub fn block(
        &self,
        key: (usize, usize),
        source: &str,
        width: usize,
        layout: Option<((u16, u16), u16)>,
    ) -> Option<Arc<Block>> {
        if !self.available || source.trim().is_empty() || source.len() > 8192 || width < 18 {
            return None;
        }
        let view = self
            .open
            .get(&key)
            .filter(|(s, _)| s.as_ref() == source)
            .map_or(View::Source, |(_, view)| *view);
        let layout = layout.filter(|_| self.graphics);
        let mut image = None;
        let mut text = None;
        let label = if view == View::Source {
            "[Preview]"
        } else if let Some(diagram) = self.cache.get(source) {
            if view == View::Graphic
                && let (Some((cell, rows)), Some(pic)) = (layout, diagram.image.as_ref())
            {
                image = Some(Arc::new(pic.diagram((width - 2) as u16, cell, rows)));
                "[Source]"
            } else if let Some(art) = diagram.ascii(width - 4) {
                text = Some(art);
                "[Source]"
            } else {
                "[Unavailable]"
            }
        } else {
            "[Cancel]"
        };
        let selected = layout.map(|_| {
            if image.is_some() {
                View::Graphic
            } else if text.is_some() {
                View::Text
            } else if label == "[Cancel]" {
                view
            } else {
                View::Source
            }
        });
        let width = image.as_ref().map_or(width, |pic| pic.diagram_width());
        let label = if layout.is_none() {
            label
        } else if width < 35 {
            "[G | T | S]"
        } else {
            "[Graphic | Text | Source]"
        };
        Some(Arc::new(Block {
            key,
            source: source.into(),
            image,
            text,
            graphics: layout.is_some(),
            selected,
            label,
        }))
    }

    pub fn select(&mut self, block: &Block, view: View) {
        if view == View::Source {
            self.open.remove(&block.key);
            return;
        }
        let source = &block.source;
        if !self.cache.contains_key(source) && !self.pending.contains_key(source) {
            if self.pending.len() >= 2 {
                return;
            }
            if self.cache.len() >= 16 {
                self.cache
                    .retain(|key, _| self.open.values().any(|(s, _)| s == key));
            }
            let (send, recv) = mpsc::channel();
            self.pending.insert(source.clone(), recv);
            let code = source.clone();
            let graphics = block.graphics;
            std::thread::spawn(move || {
                let _ = send.send(render(&code, graphics).unwrap_or_default());
            });
        }
        self.open.insert(block.key, (source.clone(), view));
    }
}

fn executable(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .find(|path| path.is_file())
}

fn run(program: &str, args: &[&str], data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Seek;
    let mut input = tempfile::tempfile().ok()?;
    input.write_all(data).ok()?;
    input.rewind().ok()?;
    let mut output = tempfile::tempfile().ok()?;
    let mut child = Command::new(executable(program)?)
        .args(args)
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .current_dir(std::env::temp_dir())
        .stdin(input)
        .stderr(Stdio::null())
        .stdout(output.try_clone().ok()?)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    if !child.wait().ok()?.success() {
        return None;
    }
    output.rewind().ok()?;
    let mut bytes = Vec::new();
    output.take(3500000).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn render(source: &str, graphics: bool) -> Option<Diagram> {
    // Only the bundled program is executable. Diagram bytes are a base64 string literal.
    let script = format!(
        "{}\n{}\ndiagram(Buffer.from('{}','base64').toString(),true,{}).then(d=>process.stdout.write(JSON.stringify(d)));",
        WORKER,
        include_str!("mermaid_ascii.js"),
        STANDARD.encode(source),
        graphics
    );
    let bytes = run("node", &["--max-old-space-size=96", "-"], script.as_bytes())?;
    let result: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let text = clean(result["layouts"][0].as_str().unwrap_or_default());
    let compact = clean(result["layouts"][1].as_str().unwrap_or_default());
    let image = result["svg"].as_str().filter(|_| graphics).and_then(|svg| {
        let bytes = run(
            "rsvg-convert",
            &["--width", "1440", "--height", "840", "--keep-aspect-ratio"],
            svg.as_bytes(),
        )?;
        Thumbnail::from_png(bytes).map(Arc::new)
    });
    Some(Diagram {
        text,
        compact,
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mermaid_terminal_formats() {
        if executable("node").is_none() {
            return;
        }
        let diagram = render("flowchart LR\n A[User] --> B[Server]", true).unwrap();
        assert!(
            diagram.text.contains("User")
                && diagram.text.contains("Server")
                && diagram.text.contains('>')
        );
        if executable("rsvg-convert").is_some() {
            assert!(diagram.image.is_some());
        }
        assert!(render("invalid", false).unwrap().text.is_empty());
        assert!(
            render("graph TD; Hello-->World;", false)
                .unwrap()
                .text
                .contains("World")
        );
    }

    #[test]
    fn mermaid_expenses_and_parallel_tasks() {
        if executable("node").is_none() {
            return;
        }
        let pie = render(
            r#"pie title Monthly Expenses
    "Rent" : 40
    "Food" : 25
    "Transport" : 15
    "Entertainment" : 10
    "Savings" : 10"#,
            true,
        )
        .unwrap();
        assert!(pie.text.contains("40%") && pie.text.contains("Savings"));
        let gantt = render(
            "gantt
    title Website Development
    dateFormat YYYY-MM-DD
    section Planning
    Requirements :a1, 2026-01-01, 5d
    Design :a2, after a1, 7d
    section Development
    Frontend :b1, after a2, 10d
    Backend :b2, after a2, 12d
    section Testing
    Quality",
            true,
        )
        .unwrap();
        assert!(gantt.text.contains("2026-01-25") && gantt.text.contains("Unscheduled"));
        let start = |task: &str| {
            gantt
                .text
                .lines()
                .find(|line| line.starts_with(task))
                .unwrap()
                .find('#')
                .unwrap()
        };
        assert_eq!(start("Frontend"), start("Backend"));
        if executable("rsvg-convert").is_some() {
            assert!(pie.image.is_some());
            let image = gantt.image.unwrap().diagram(105, (10, 20), 24);
            assert!(image.rows().len() > 14);
            let clipped = image.visible_rows(4, 0, 9, 3);
            assert_eq!(clipped.rows(), 0..9);
        }
    }
    #[test]
    fn mermaid_weekend_schedule_uses_latest_predecessor() {
        if executable("node").is_none() {
            return;
        }
        let chart = render(
            r#"gantt
    title Software Development Timeline
    dateFormat YYYY-MM-DD
    axisFormat %b %d
    excludes weekends

    section Planning
    Requirements gathering :done, a1, 2026-03-02, 3d
    Project planning       :done, a2, after a1, 2d

    section Design
    UI/UX design           :active, b1, after a2, 5d
    Database design        :b2, after a2, 3d

    section Development
    Frontend development   :c1, after b1, 10d
    Backend development    :c2, after b2, 10d

    section Testing
    Integration testing    :crit, d1, after c1 c2, 5d
    Bug fixes              :d2, after d1, 3d

    section Deployment
    Production release     :milestone, e1, after d2, 0d
"#,
            true,
        )
        .unwrap();
        assert!(chart.text.contains("Mar 02") && chart.text.contains("Apr 09"));
        assert!(chart.text.contains("* 2026-04-09"));
        for status in ["3d done", "5d active", "5d crit"] {
            assert!(chart.text.contains(status));
        }
        if executable("rsvg-convert").is_some() {
            assert!(chart.image.is_some());
        }
    }
    #[test]
    fn ascii_preview_toggles_in_place_without_graphics() {
        let mut diagrams = Diagrams {
            available: true,
            graphics: false,
            ..Default::default()
        };
        let draw = |d: &Diagrams| {
            crate::chat_markdown::render_with_previews(
                "```mermaid\nflowchart LR\nA-->B\n```",
                42,
                |s, _| vec![s.into()],
                |s, _| vec![s.into()],
                crate::tui_theme::THEMES[0].2,
                &mut |source| d.block((1, 1), source, 42, None),
            )
        };
        let source = draw(&diagrams);
        let header = source
            .iter()
            .find(|l| l.text.ends_with("[Preview]─╮"))
            .unwrap();
        let block = &header.mermaid.as_ref().unwrap().0;
        diagrams.cache.insert(
            block.source.clone(),
            Diagram {
                text: "-".repeat(80),
                compact: "[A]---->[B]".into(),
                ..Default::default()
            },
        );
        diagrams.select(block, View::Text);
        let preview = draw(&diagrams);
        assert!(preview.iter().any(|l| l.text.ends_with("[Source]─╮")));
        assert!(preview.iter().any(|l| l.text.contains("[A]---->[B]")));
        assert!(preview.iter().all(|l| !l.text.contains("A-->B")));
        diagrams.select(block, View::Source);
        assert!(draw(&diagrams).iter().any(|l| l.text.contains("A-->B")));
    }

    #[test]
    fn mermaid_ascii_layouts() {
        if executable("node").is_none() {
            return;
        }
        for (code, expected) in [
            ("flowchart LR\nA-->|Yes|B", "Yes>"),
            ("stateDiagram-v2\n[*] --> A\nA --> [*]", "End"),
            ("classDiagram\nAnimal <|-- Duck\nDog --|> Animal", "Dog"),
            ("mindmap\n root((Launch))\n   Budget", "-- Budget"),
            ("timeline\n 2026 : Done", "-- Done"),
            ("journey\n section Demo\n Deploy: 4: Alice", "####."),
            ("gitGraph\n commit\n branch develop\n commit", "develop"),
            ("xychart-beta\n bar [1,2,3]", "###"),
            ("quadrantChart\n A: [0.2,0.3]", "0.2"),
            ("packet-beta\n 0-7: \"Header\"", "8b"),
            ("sankey-beta\n Source,A,15", "> A"),
            ("kanban\n Todo\n   t[Fix build]", "Fix build"),
            (
                "requirementDiagram\n requirement support {\n id: one\n }",
                "support",
            ),
        ] {
            let d = render(code, false).unwrap();
            assert!(d.image.is_none());
            assert!(
                d.text.is_ascii() && d.text.contains(expected),
                "{code}: {}",
                d.text
            );
            assert!(
                d.ascii(32)
                    .unwrap()
                    .lines()
                    .all(|s| crate::terminal_cells::cells(s) <= 32)
            );
        }
    }

    #[test]
    fn inline_preview_is_right_aligned_and_scoped_to_one_block() {
        let palette = crate::tui_theme::THEMES[0].2;
        let mut diagrams = Diagrams {
            available: true,
            graphics: true,
            ..Default::default()
        };
        let code = "flowchart LR\nA-->B\n";
        let message = format!("Before\n\n```mermaid\n{code}```\n\n```mermaid\n{code}```\n\nAfter");
        let draw = |diagrams: &Diagrams| {
            let mut ordinal = 0;
            crate::chat_markdown::render_with_previews(
                &message,
                76,
                |s, _| vec![s.into()],
                |s, _| vec![s.into()],
                palette,
                &mut |source| {
                    ordinal += 1;
                    diagrams.block((7, ordinal), source, 76, Some(((10, 20), 16)))
                },
            )
        };
        let source = draw(&diagrams);
        let header = source
            .iter()
            .find(|line| line.text.ends_with("[Graphic | Text | Source]─╮"))
            .unwrap();
        assert_eq!(crate::terminal_cells::cells(&header.text), 76);
        let block = &header.mermaid.as_ref().unwrap().0;
        diagrams.cache.insert(
            block.source.clone(),
            Diagram {
                text: "ASCII".into(),
                image: Some(Arc::new(
                    Thumbnail::from_pixels(image::RgbaImage::new(80, 40)).unwrap(),
                )),
                ..Default::default()
            },
        );
        assert!(matches!(block.view_at(2), Some(View::Graphic)));
        assert!(matches!(block.view_at(12), Some(View::Text)));
        assert!(matches!(block.view_at(20), Some(View::Source)));
        diagrams.select(block, View::Graphic);
        let inline = draw(&diagrams);
        let graphic: Vec<_> = inline
            .iter()
            .filter(|line| {
                line.mermaid
                    .as_ref()
                    .is_some_and(|(block, _)| block.image.is_some())
            })
            .collect();
        assert_eq!(graphic.len(), 18);
        assert!(
            graphic
                .iter()
                .all(|line| crate::terminal_cells::cells(&line.text) == 66)
        );
        assert!(
            graphic[1..17]
                .iter()
                .all(|line| line.text.starts_with('│') && line.text.ends_with('│'))
        );
        assert!(
            inline
                .iter()
                .any(|line| line.text.ends_with("[Graphic | Text | Source]─╮"))
        );
        assert_eq!(
            inline
                .iter()
                .filter(|line| line.text.contains("A-->B"))
                .count(),
            1
        );
        assert_eq!(inline.first().unwrap().text, "Before");
        assert_eq!(inline.last().unwrap().text, "After");
        assert!(
            inline
                .iter()
                .any(|l| l.mermaid.as_ref().is_some_and(|(b, _)| b.image.is_some()))
        );
        diagrams.select(block, View::Text);
        let art = draw(&diagrams);
        assert!(art.iter().any(|l| l.text.contains("ASCII")));
        assert!(
            art.iter()
                .all(|l| l.mermaid.as_ref().is_none_or(|(b, _)| b.image.is_none()))
        );
        diagrams.select(block, View::Source);
        assert_eq!(
            draw(&diagrams)
                .iter()
                .filter(|line| line.text.contains("A-->B"))
                .count(),
            2
        );
        diagrams.available = false;
        assert!(
            draw(&diagrams)
                .iter()
                .all(|line| line.mermaid.is_none() && !line.text.contains("[Preview]"))
        );
    }
}
