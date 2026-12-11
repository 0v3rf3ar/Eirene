use crossterm::style::Color;
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, LazyLock, Mutex};

pub struct RainRow {
    pub text: String,
    pub colors: Vec<Color>,
}

type RainFrames = Arc<Mutex<Option<Vec<RainRow>>>>;

pub struct Thunderstorm {
    child: Child,
    latest: RainFrames,
    pub rows: Vec<RainRow>,
}

impl Thunderstorm {
    pub fn start(width: usize, height: usize) -> io::Result<Self> {
        let home = std::env::home_dir();
        let data = home.as_ref().map(|home| home.join(".local/share/nivarra"));
        let theme = home
            .as_ref()
            .and_then(|home| {
                std::fs::read_to_string(home.join(".config/nivarra/hypr/theme-env")).ok()
            })
            .unwrap_or_default();
        let theme_color = |key: &str, fallback: &str| {
            theme
                .lines()
                .filter_map(|line| line.split_once('='))
                .filter(|(name, _)| *name == key)
                .map(|(_, value)| value.trim().trim_start_matches('#'))
                .rfind(|value| value.len() == 6 && value.bytes().all(|ch| ch.is_ascii_hexdigit()))
                .unwrap_or(fallback)
                .to_owned()
        };
        let accent = theme_color("ACCENT", "7aa2f7");
        let foreground = theme_color("FOREGROUND", "c0caf5");
        let renderer = data
            .map(|data| data.join("bin/tte"))
            .filter(|path| path.is_file())
            .or_else(|| {
                home.map(|home| home.join(".local/bin/tte"))
                    .filter(|path| path.is_file())
            })
            .unwrap_or_else(|| "tte".into());
        let mut command = Command::new(renderer);
        command.args([
            "--frame-rate",
            "60",
            "--no-restore-cursor",
            "--no-eol",
            "--terminal-background-color",
            "000000",
            "--canvas-width",
            &width.to_string(),
            "--canvas-height",
            &height.to_string(),
            "--ignore-terminal-dimensions",
            "--anchor-canvas",
            "c",
            "--anchor-text",
            "c",
        ]);
        if std::env::var_os("NO_COLOR").is_some() {
            command.arg("--no-color");
        }
        let mut child = command
            .args([
                "thunderstorm",
                "--final-gradient-stops",
                &accent,
                &foreground,
                "--final-gradient-direction",
                "diagonal",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    io::Error::new(error.kind(), "/rain requires TerminalTextEffects (tte)")
                } else {
                    error
                }
            })?;
        let mut stdout = child.stdout.take().expect("renderer stdout");
        let latest = RainFrames::default();
        let receiver = Arc::clone(&latest);
        let mut storm = Self {
            child,
            latest,
            rows: Vec::new(),
        };
        // One invisible character lets the original effect run its text fade and start the storm.
        if let Some(mut input) = storm.child.stdin.take() {
            input.write_all("⠀\n".as_bytes())?;
        }
        std::thread::spawn(move || {
            let marker = format!("\x1b7\x1b[{height}A");
            let mut buffer = Vec::new();
            let mut chunk = [0; 8192];
            while let Ok(count @ 1..) = stdout.read(&mut chunk) {
                buffer.extend_from_slice(&chunk[..count]);
                while let Some(end) = buffer.windows(2).position(|bytes| bytes == b"\x1b8") {
                    let frame = buffer.drain(..end + 2).collect::<Vec<_>>();
                    if let Some(data) = frame.strip_prefix(marker.as_bytes()) {
                        let data = String::from_utf8_lossy(&data[..data.len() - 2]);
                        let rows = data
                            .lines()
                            .take(height)
                            .map(|row| decode_row(row, width))
                            .collect();
                        if let Ok(mut latest) = receiver.lock() {
                            *latest = Some(rows);
                        }
                    }
                }
                // A failed renderer or a different output format must not grow the buffer indefinitely.
                if buffer.len() > width * height * 64 + 4096 {
                    break;
                }
            }
        });
        Ok(storm)
    }

    pub fn refresh(&mut self) -> bool {
        if let Ok(mut latest) = self.latest.lock()
            && let Some(rows) = latest.take()
        {
            self.rows = rows;
            return true;
        }
        false
    }

    pub fn status(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }
}

fn decode_row(row: &str, width: usize) -> RainRow {
    static ESCAPES: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").expect("SGR expression"));
    let mut result = RainRow {
        text: String::new(),
        colors: Vec::new(),
    };
    let mut last = 0;
    let mut color = Color::Reset;
    let mut push = |text: &str, color| {
        for glyph in text
            .chars()
            .filter(|ch| !ch.is_control())
            .take(width.saturating_sub(result.colors.len()))
        {
            let visible = matches!(glyph, '\\' | '/' | '|' | '.' | ',' | '*' | '\'');
            result.text.push(if visible { glyph } else { ' ' });
            result
                .colors
                .push(if visible { color } else { Color::Reset });
        }
    };
    for escape in ESCAPES.find_iter(row) {
        push(&row[last..escape.start()], color);
        let parameters = &escape.as_str()[2..escape.as_str().len() - 1];
        color = if let Some(rgb) = parameters.strip_prefix("38;2;") {
            let mut channels = rgb.split(';').map(str::parse::<u8>);
            match (channels.next(), channels.next(), channels.next()) {
                (Some(Ok(r)), Some(Ok(g)), Some(Ok(b))) => Color::Rgb { r, g, b },
                _ => Color::Reset,
            }
        } else if matches!(parameters, "" | "0" | "39") {
            Color::Reset
        } else {
            color
        };
        last = escape.end();
    }
    push(&row[last..], color);
    result.text.truncate(result.text.trim_end().len());
    result.colors.truncate(result.text.len());
    result
}

impl Drop for Thunderstorm {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
