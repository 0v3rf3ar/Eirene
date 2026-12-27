use crossterm::style::Color;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub enum ActivityState {
    Running,
    Success,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Palette {
    pub foreground: Color,
    pub background: Color,
    pub accent: Color,
    pub rule: Color,
    pub detail: Color,
    pub sent: Color,
    pub surface: Color,
    nivarra: bool,
}

const MATRIX_GREEN: u32 = 0x00ff41;
const MATRIX_SECONDARY: u32 = 0x00b82f;

/// The system theme key: follow the desktop theme instead of a fixed palette.
pub const SYSTEM: &str = "system";

pub fn aside_question(theme: &str, plain: bool) -> Color {
    if !plain && let Some(palette) = nivarra_palette(theme) {
        return palette.dim_text();
    }
    rgb(if plain {
        0x8b949e
    } else {
        match theme {
            "matrix" => MATRIX_SECONDARY,
            "dracula" => 0x6272a4,
            "solarized-dark" => 0x586e75,
            "monokai" => 0x75715e,
            "one-dark" => 0x5c6370,
            "ayu-dark" => 0x626a73,
            "night-owl" => 0x637777,
            "solarized-light" => 0x93a1a1,
            "gruvbox-light" => 0x7c6f64,
            _ => 0x8b949e,
        }
    })
}

pub fn scrollbar_colors(theme: &str) -> (Color, Color) {
    if let Some(palette) = nivarra_palette(theme) {
        return (palette.accent, palette.background);
    }
    // Track and thumb colors from the frozen Textual theme color system.
    let (thumb, track) = match theme {
        "matrix" => (0x008322, 0x000000),
        "dracula" => (0x5a4a79, 0x181a25),
        "solarized-dark" => (0x0f476a, 0x001b25),
        "monokai" => (0x711d38, 0x171812),
        "one-dark" => (0x355674, 0x181c23),
        "ayu-dark" => (0x5c4820, 0x000000),
        "night-owl" => (0x344474, 0x000018),
        "solarized-light" => (0x99becf, 0xe7e0cd),
        "gruvbox-light" => (0xcf9a6c, 0xe5dbb2),
        _ => return (Color::DarkGrey, Color::Reset),
    };
    (rgb(thumb), rgb(track))
}

// Nivarra values come from the installed theme pack’s colors.toml files.
pub const THEMES: &[(&str, &str, Palette)] = &[
    ("default", "Default", Palette::fallback(Color::DarkGrey)),
    // The entry exists for listings; `Palette::named` resolves "system"
    // dynamically from the desktop instead of reading this placeholder.
    ("system", "System", Palette::fallback(Color::DarkGrey)),
    (
        "solitude",
        "Solitude",
        nivarra(
            0xcacccc,
            0x101315,
            0x798186,
            0x9fa5a9,
            0x4b4e55,
            [0xa5aeb4, 0x343d41],
        ),
    ),
    (
        "matrix",
        "Matrix",
        palette(
            MATRIX_GREEN,
            0x000000,
            MATRIX_GREEN,
            MATRIX_SECONDARY,
            MATRIX_SECONDARY,
            0x082511,
        ),
    ),
    (
        "gruvbox",
        "Gruvbox",
        nivarra(
            0xd4be98,
            0x282828,
            0x7daea3,
            0xa9b665,
            0x928374,
            [0xebdbb2, 0xd65d0e],
        ),
    ),
    (
        "catppuccin",
        "Catppuccin Mocha",
        nivarra(
            0xcdd6f4,
            0x1e1e2e,
            0x89b4fa,
            0xa6e3a1,
            0x585b70,
            [0x1e1e2e, 0xf5e0dc],
        ),
    ),
    (
        "dracula",
        "Dracula",
        palette(0xf8f8f2, 0x282a36, 0xbd93f9, 0x50fa7b, 0xbfc0d0, 0x44475a),
    ),
    (
        "nord",
        "Nord",
        nivarra(
            0xd8dee9,
            0x2e3440,
            0x81a1c1,
            0xa3be8c,
            0x4c566a,
            [0xd8dee9, 0x4c566a],
        ),
    ),
    (
        "tokyo-night",
        "Tokyo Night",
        nivarra(
            0xa9b1d6,
            0x1a1b26,
            0x7aa2f7,
            0x9ece6a,
            0x444b6a,
            [0xc0caf5, 0x7aa2f7],
        ),
    ),
    (
        "solarized-dark",
        "Solarized Dark",
        palette(0x839496, 0x002b36, 0x268bd2, 0x859900, 0x93a1a1, 0x073642),
    ),
    (
        "monokai",
        "Monokai",
        palette(0xf8f8f2, 0x272822, 0xf92672, 0xa6e22e, 0xcfcfc2, 0x3e3d32),
    ),
    (
        "one-dark",
        "One Dark",
        palette(0xabb2bf, 0x282c34, 0x61afef, 0x98c379, 0x9aa2b1, 0x353b45),
    ),
    (
        "rose-pine",
        "Rosé Pine",
        nivarra(
            0x575279,
            0xfaf4ed,
            0x56949f,
            0x286983,
            0x9893a5,
            [0x575279, 0xdfdad9],
        ),
    ),
    (
        "ayu-dark",
        "Ayu Dark",
        palette(0xbfbdb6, 0x0b0e14, 0xe6b450, 0xaad94c, 0x9a9891, 0x1f2430),
    ),
    (
        "everforest",
        "Everforest",
        nivarra(
            0xd3c6aa,
            0x2d353b,
            0x7fbbb3,
            0xa7c080,
            0x475258,
            [0x2d353b, 0xd3c6aa],
        ),
    ),
    (
        "kanagawa",
        "Kanagawa",
        nivarra(
            0xdcd7ba,
            0x1f1f28,
            0x7e9cd8,
            0x76946a,
            0x727169,
            [0xc8c093, 0x2d4f67],
        ),
    ),
    (
        "night-owl",
        "Night Owl",
        palette(0xd6deeb, 0x011627, 0x82aaff, 0xaddb67, 0xa7b6cc, 0x0b2942),
    ),
    (
        "solarized-light",
        "Solarized Light",
        palette(0x657b83, 0xfdf6e3, 0x268bd2, 0x859900, 0x657b83, 0xeee8d5),
    ),
    (
        "gruvbox-light",
        "Gruvbox Light",
        palette(0x3c3836, 0xfbf1c7, 0xaf3a03, 0x79740e, 0x665c54, 0xebdbb2),
    ),
    (
        "latte",
        "Catppuccin Latte",
        nivarra(
            0x4c4f69,
            0xeff1f5,
            0x1e66f5,
            0x40a02b,
            0xacb0be,
            [0xeff1f5, 0xdc8a78],
        ),
    ),
    (
        "aetheria",
        "Aetheria",
        nivarra(
            0x14b9b5,
            0x0e091d,
            0xbe3f50,
            0xe20342,
            0xc53253,
            [0x0e091d, 0x14b9b5],
        ),
    ),
    (
        "andromeda",
        "Andromeda",
        nivarra(
            0xe5e5e5,
            0x23262e,
            0x7daea3,
            0x00e8c6,
            0x666666,
            [0x23262e, 0xd65d0e],
        ),
    ),
    (
        "dark-pastel",
        "Dark Pastel",
        nivarra(
            0xffffff,
            0x000000,
            0x55ffff,
            0x55ff55,
            0x555555,
            [0xffffff, 0x333333],
        ),
    ),
    (
        "ethereal",
        "Ethereal",
        nivarra(
            0xffcead,
            0x060b1e,
            0x7d82d9,
            0x92a593,
            0x6d7db6,
            [0x060b1e, 0xffcead],
        ),
    ),
    (
        "event-horizon",
        "Event Horizon",
        nivarra(
            0xcbced0,
            0x1c1e26,
            0x26bbd9,
            0x29d398,
            0x6f6f70,
            [0x1c1e26, 0x2e303e],
        ),
    ),
    (
        "flexoki-light",
        "Flexoki Light",
        nivarra(
            0x100f0f,
            0xfffcf0,
            0x205ea6,
            0x879a39,
            0x100f0f,
            [0x100f0f, 0xcecdc3],
        ),
    ),
    (
        "hackerman",
        "Hackerman",
        nivarra(
            0xddf7ff,
            0x0b0c16,
            0x82fb9c,
            0x4fe88f,
            0x6a6e95,
            [0x0b0c16, 0xddf7ff],
        ),
    ),
    (
        "last-horizon",
        "Last Horizon",
        nivarra(
            0xfafcfb,
            0x0c0b0c,
            0xb59790,
            0x87a9b0,
            0x584e51,
            [0xe2dddc, 0x584e51],
        ),
    ),
    (
        "lumon",
        "Lumon",
        nivarra(
            0xd6e2ee,
            0x16242d,
            0x8bc9eb,
            0x5e95bc,
            0x304860,
            [0x1b2d40, 0x4d9ed3],
        ),
    ),
    (
        "matte-black",
        "Matte Black",
        nivarra(
            0xbebebe,
            0x121212,
            0xe68e0d,
            0xffc107,
            0x8a8a8d,
            [0xbebebe, 0x515151],
        ),
    ),
    (
        "miasma",
        "Miasma",
        nivarra(
            0xc2c2b0,
            0x222222,
            0x78824b,
            0x5f875f,
            0x666666,
            [0xc2c2b0, 0x78824b],
        ),
    ),
    (
        "osaka-jade",
        "Osaka Jade",
        nivarra(
            0xc1c497,
            0x111c18,
            0x509475,
            0x549e6a,
            0x53685b,
            [0x111c18, 0xc1c497],
        ),
    ),
    (
        "retro-82",
        "Retro 82",
        nivarra(
            0xf6dcac,
            0x05182e,
            0xfaa968,
            0x028391,
            0x134e5a,
            [0x00172e, 0xfaa968],
        ),
    ),
    (
        "ristretto",
        "Ristretto",
        nivarra(
            0xe6d9db,
            0x2c2525,
            0xf38d70,
            0xadda78,
            0x948a8b,
            [0xe6d9db, 0x403e41],
        ),
    ),
    (
        "vantablack",
        "Vantablack",
        nivarra(
            0xffffff,
            0x000000,
            0x8d8d8d,
            0xb6b6b6,
            0x5c5c5c,
            [0x000000, 0xffffff],
        ),
    ),
    (
        "vantawhite",
        "Vantawhite",
        nivarra(
            0x000000,
            0xffffff,
            0x6e6e6e,
            0x3a3a3a,
            0xc0c0c0,
            [0xffffff, 0x1a1a1a],
        ),
    ),
];

pub fn description(name: &str) -> &'static str {
    match name {
        "default" => "Terminal-native colors with a transparent-compatible background.",
        "system" => {
            "Follows your desktop: nivarra colors when installed, else your terminal's own palette."
        }
        "matrix" => "Bright green text and darker green details on pure black.",
        "gruvbox" => "Warm sand text and jade accents on brown-black.",
        "catppuccin" => "Mocha with soft blue accents on dark lavender.",
        "dracula" => "The classic purple, pink, cyan, and green dark palette.",
        "nord" => "Cool arctic blues with restrained green and amber accents.",
        "tokyo-night" => "Deep navy with luminous blue, violet, green, and gold.",
        "solarized-dark" => "Low-contrast blue-black with Solarized blue and yellow.",
        "monokai" => "Charcoal with vivid pink, green, yellow, and orange.",
        "one-dark" => "Atom's balanced charcoal, blue, green, and amber palette.",
        "rose-pine" => "Rosé Pine Dawn with muted purple ink and foam blue on warm paper.",
        "ayu-dark" => "Near-black with warm gold, lime, cyan, and coral accents.",
        "everforest" => "Soft forest greens with warm orange and aqua on slate.",
        "kanagawa" => "Ink-wash palette with crystal blue, spring green, and sakura.",
        "night-owl" => "Midnight navy with bright blue, lime, and teal for late work.",
        "solarized-light" => "Solarized on warm paper: blue, green, and cyan on cream.",
        "gruvbox-light" => "Gruvbox on light parchment with burnt orange and olive.",
        "latte" => "Catppuccin Latte with blue accents on a cool light page.",
        "solitude" => "Cool gray text and steel accents on a near-black background.",
        _ if nivarra_palette(name).is_some() => "Nivarra theme.",
        _ => "",
    }
}

pub fn resolve(name: &str) -> Option<&'static str> {
    let name = name.trim().to_lowercase().replace(['_', ' '], "-");
    match name.as_str() {
        "catppuccin-latte" => return Some("latte"),
        "white" | "vantawhit" => return Some("vantawhite"),
        "auto" | "desktop" => return Some(SYSTEM),
        _ => {}
    }
    if name.is_empty() {
        return None;
    }
    if let Some(&(key, _, _)) = THEMES.iter().find(|(key, _, _)| *key == name) {
        return Some(key);
    }
    let mut matches = THEMES.iter().filter(|(key, _, _)| key.starts_with(&name));
    let key = matches.next()?.0;
    matches.next().is_none().then_some(key)
}

pub fn art_heat(theme: &str, heat: f64) -> (Color, crossterm::style::Attribute) {
    use crossterm::style::Attribute;
    if let Some(palette) = nivarra_palette(theme) {
        return if heat < 0.25 {
            (palette.accent, Attribute::Dim)
        } else if heat < 0.75 {
            (palette.accent, Attribute::Reset)
        } else {
            (palette.foreground, Attribute::Bold)
        };
    }
    let colors: &[u32] = match theme {
        "matrix" => &[0x008322, MATRIX_SECONDARY, MATRIX_GREEN],
        "dracula" => &[0xbd93f9, 0xff79c6, 0xbfc0d0, 0xf1fa8c],
        "solarized-dark" => &[0xd33682, 0x268bd2, 0xb58900, 0x93a1a1],
        "monokai" => &[0xf92672, 0xae81ff, 0xcfcfc2, 0xe6db74],
        "one-dark" => &[0xc678dd, 0x9aa2b1, 0x61afef, 0xe5c07b],
        "ayu-dark" => &[0x9a9891, 0xd2a6ff, 0xe6b450, 0xffb454],
        "night-owl" => &[0xc792ea, 0x82aaff, 0xa7b6cc, 0xecc48d],
        "solarized-light" => &[0xb58900, 0x268bd2, 0x657b83, 0xd33682],
        "gruvbox-light" => &[0xb57614, 0xaf3a03, 0x665c54, 0x8f3f71],
        _ => &[],
    };
    let top = colors.len().max(1) + 1;
    let level = (heat.clamp(0.0, 1.0) * top as f64).round_ties_even() as usize;
    let attribute = match level {
        0 => Attribute::Dim,
        level if level == top => Attribute::Bold,
        _ => Attribute::Reset,
    };
    let color = colors
        .get(level.saturating_sub(1).min(colors.len().saturating_sub(1)))
        .map_or(Color::Reset, |color| rgb(*color));
    (color, attribute)
}

impl Palette {
    pub fn light_background(self) -> bool {
        match self.background {
            Color::Rgb { r, g, b } => {
                299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) >= 127_500
            }
            Color::Reset => std::env::var("COLORFGBG").ok().is_some_and(|colors| {
                matches!(colors.rsplit(';').next(), Some("7" | "11" | "14" | "15"))
            }),
            _ => false,
        }
    }

    pub fn reply_accent(self) -> Color {
        match (self.accent, self.detail) {
            (Color::Reset, Color::Reset) => Color::Reset,
            (Color::Reset, _) => Color::Cyan,
            (accent, _) => accent,
        }
    }

    /// Inline code takes the theme's second color when it carries real
    /// chroma. Single-color themes get a soft gold that stands out from the
    /// accent without shouting.
    pub fn inline_code(self) -> Color {
        let Some(second) = approx_rgb(self.rule).filter(|second| chroma(*second) >= 0.15) else {
            return if self.reply_accent() == Color::Reset {
                Color::Reset
            } else {
                standout(self.light_background())
            };
        };
        Color::Rgb {
            r: second.0,
            g: second.1,
            b: second.2,
        }
    }

    /// The two text colors of a key/value panel: the accent labels and the
    /// theme's second color carries the values. When the second color sits
    /// too close to the accent in hue, single-hue themes take the accent's
    /// complement instead, so both sides of the panel stay visibly distinct.
    pub fn panel_pair(self) -> (Color, Color) {
        let accent = self.reply_accent();
        let second = self.inline_code();
        if accent == Color::Reset {
            return (accent, second);
        }
        let separated = match (approx_rgb(accent), approx_rgb(second)) {
            (Some(a), Some(b)) => {
                let (ha, sa, va) = to_hsv(a);
                let (hb, sb, vb) = to_hsv(b);
                let gap = ((ha - hb + 360.0) % 360.0).min((hb - ha + 360.0) % 360.0);
                (sa * va < 0.15) != (sb * vb < 0.15) || gap >= 40.0
            }
            _ => true,
        };
        if separated {
            return (accent, second);
        }
        let value = match approx_rgb(accent).map(to_hsv) {
            Some((hue, saturation, brightness)) if saturation * brightness >= 0.15 => {
                let brightness = if self.light_background() {
                    brightness.min(0.62)
                } else {
                    brightness.max(0.8)
                };
                let (r, g, b) = from_hsv((hue + 180.0) % 360.0, saturation, brightness);
                Color::Rgb { r, g, b }
            }
            _ => standout(self.light_background()),
        };
        (accent, value)
    }

    /// Semantic colors for state indicators — a connected green, a warning
    /// amber-orange sitting between yellow and orange, and a neutral grey —
    /// tuned to the theme itself: dark palettes take bright, luminous values
    /// while light palettes take deep ones, and each is softened slightly
    /// toward the theme's own background so it sits inside the palette. A
    /// colorless terminal (NO_COLOR) keeps every state monochrome.
    pub fn status_colors(self) -> (Color, Color, Color) {
        if self.foreground == Color::Reset
            && self.background == Color::Reset
            && self.detail == Color::Reset
        {
            return (Color::Reset, Color::Reset, Color::Reset);
        }
        let neutral = match self.dim_text() {
            Color::Reset => Color::DarkGrey,
            color => color,
        };
        (self.status_hue(130.0), self.status_hue(42.0), neutral)
    }

    fn status_hue(self, degrees: f64) -> Color {
        let backdrop = approx_rgb(self.background);
        let dark = !self.light_background();

        let (saturation, value) = if dark { (0.68, 0.88) } else { (0.85, 0.55) };
        let (r, g, b) = from_hsv(degrees, saturation, value);
        let mut channels = [r, g, b];
        if let Some((br, bg, bb)) = backdrop {
            for (channel, behind) in channels.iter_mut().zip([br, bg, bb]) {
                *channel = ((u16::from(*channel) * 85 + u16::from(behind) * 15) / 100) as u8;
            }
        }
        Color::Rgb {
            r: channels[0],
            g: channels[1],
            b: channels[2],
        }
    }

    pub fn activity_indicator(self, status: ActivityState) -> Color {
        if self.foreground == Color::Reset && self.detail == Color::Reset {
            return Color::Reset;
        }
        let color = self.status_hue(match status {
            ActivityState::Running => 207.0,
            ActivityState::Success => 130.0,
            ActivityState::Cancelled => 42.0,
            ActivityState::Failed => 355.0,
        });
        // Keep the status hue when lifting contrast on a tinted background.
        let target = readable(color, self.background);
        if color == target {
            return color;
        }
        let (r, g, b) = approx_rgb(color).unwrap();
        let edge = if target == rgb(0) { 0 } else { 255 };
        for step in 1..10u16 {
            let mix = |v: u8| ((u16::from(v) * (10 - step) + edge * step) / 10) as u8;
            let candidate = Color::Rgb {
                r: mix(r),
                g: mix(g),
                b: mix(b),
            };
            if readable(candidate, self.background) == candidate {
                return candidate;
            }
        }
        target
    }

    /// A soft accent tint for menu and overlay text.
    pub fn soft_accent(self) -> Color {
        match (self.foreground, self.reply_accent()) {
            (
                Color::Rgb {
                    r: fr,
                    g: fg,
                    b: fb,
                },
                Color::Rgb { r, g, b },
            ) => {
                let tint = |text, accent| ((2 * u16::from(text) + u16::from(accent)) / 3) as u8;
                Color::Rgb {
                    r: tint(fr, r),
                    g: tint(fg, g),
                    b: tint(fb, b),
                }
            }
            (Color::Reset, Color::Cyan) if self.light_background() => Color::DarkCyan,
            (_, accent) => accent,
        }
    }

    pub fn shell_color(self, dim: bool) -> Color {
        if dim && self.accent != Color::Reset {
            self.working_color(2)
        } else {
            self.accent
        }
    }

    pub fn working_color(self, level: usize) -> Color {
        let color = match self.accent {
            Color::Reset => rgb(0xd9d9d9),
            color => color,
        };
        let Color::Rgb { r, g, b } = color else {
            return color;
        };
        let (br, bg, bb) = match self.background {
            Color::Rgb { r, g, b } => (r, g, b),
            _ => (0, 0, 0),
        };
        let weight = [100, 80, 60, 45, 30][level];
        let blend =
            |fg, bg| ((u16::from(fg) * weight + u16::from(bg) * (100 - weight)) / 100) as u8;
        Color::Rgb {
            r: blend(r, br),
            g: blend(g, bg),
            b: blend(b, bb),
        }
    }

    pub fn artifact_colors(self) -> (Color, Color) {
        let icon = if self.background == Color::Reset {
            if self.detail == Color::Reset {
                Color::Reset
            } else {
                Color::Grey
            }
        } else if self.accent == self.foreground {
            self.blended_text(82)
        } else if let (
            Color::Rgb { r, g, b },
            Color::Rgb {
                r: fr,
                g: fg,
                b: fb,
            },
        ) = (self.accent, self.foreground)
        {
            let brighten = |accent: u8, foreground: u8| {
                ((u16::from(accent) + u16::from(foreground)) / 2) as u8
            };
            Color::Rgb {
                r: brighten(r, fr),
                g: brighten(g, fg),
                b: brighten(b, fb),
            }
        } else {
            self.accent
        };
        (icon, self.foreground)
    }

    pub fn dim_text(self) -> Color {
        self.blended_text(66)
    }

    pub fn diff_rule(self) -> Color {
        self.blended_text(30)
    }

    pub fn diff_toggle_colors(self) -> (Color, Color) {
        let surface = self.blended_text(15);
        let text = match surface {
            Color::Rgb { r, g, b } => {
                let brightness = 299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b);
                let contrast = if brightness < 127_500 { 255 } else { 0 };
                let blend = |value| ((13 * u16::from(value) + 87 * contrast) / 100) as u8;
                Color::Rgb {
                    r: blend(r),
                    g: blend(g),
                    b: blend(b),
                }
            }
            _ => self.foreground,
        };
        (text, surface)
    }

    fn blended_text(self, weight: u16) -> Color {
        match (self.foreground, self.background) {
            (
                Color::Rgb { r, g, b },
                Color::Rgb {
                    r: br,
                    g: bg,
                    b: bb,
                },
            ) => {
                let blend = |foreground: u8, background: u8| {
                    ((u16::from(foreground) * weight + u16::from(background) * (100 - weight))
                        / 100) as u8
                };
                Color::Rgb {
                    r: blend(r, br),
                    g: blend(g, bg),
                    b: blend(b, bb),
                }
            }
            _ => self.foreground,
        }
    }

    pub fn named(theme: &str) -> Self {
        if std::env::var_os("NO_COLOR").is_some() {
            return Self::fallback(Color::Reset);
        }
        if theme == SYSTEM {
            return Self::system();
        }
        THEMES.iter().find(|(key, _, _)| *key == theme).map_or_else(
            || Self::fallback(Color::DarkGrey),
            |(_, _, palette)| *palette,
        )
    }

    /// The system theme follows the desktop: an installed nivarra theme pack
    /// wins, then a GTK theme name that matches a built-in palette, and
    /// finally the terminal's own colors. The result is cached briefly so the
    /// interface loop can keep polling while the desktop theme changes.
    pub fn system() -> Palette {
        static CACHE: Mutex<Option<(Instant, Palette)>> = Mutex::new(None);
        let Ok(mut cache) = CACHE.lock() else {
            return Self::system_under(std::env::home_dir().as_deref());
        };
        if let Some((at, palette)) = cache.as_ref().copied()
            && at.elapsed() < Duration::from_secs(1)
        {
            return palette;
        }
        let palette = Self::system_under(std::env::home_dir().as_deref());
        *cache = Some((Instant::now(), palette));
        palette
    }

    fn system_under(home: Option<&Path>) -> Palette {
        nivarra_colors(home)
            .or_else(|| nivarra_theme_env(home))
            .or_else(|| gtk_palette(home))
            .unwrap_or_else(|| Palette::fallback(Color::DarkGrey))
    }

    const fn fallback(detail: Color) -> Self {
        Self {
            foreground: Color::Reset,
            background: Color::Reset,
            accent: Color::Reset,
            rule: detail,
            detail,
            nivarra: false,
            sent: if matches!(detail, Color::Reset) {
                Color::Reset
            } else {
                rgb(0xf8f8f2)
            },
            surface: if matches!(detail, Color::Reset) {
                Color::Reset
            } else {
                rgb(0x30343a)
            },
        }
    }
}

const fn palette(fg: u32, bg: u32, accent: u32, rule: u32, detail: u32, surface: u32) -> Palette {
    Palette {
        foreground: rgb(fg),
        background: rgb(bg),
        accent: rgb(accent),
        rule: rgb(rule),
        detail: rgb(detail),
        sent: if surface == 0x30343a {
            rgb(0xf8f8f2)
        } else {
            rgb(accent)
        },
        surface: rgb(surface),
        nivarra: false,
    }
}

fn nivarra_palette(theme: &str) -> Option<Palette> {
    if theme == SYSTEM {
        let palette = Palette::system();
        return palette.nivarra.then_some(palette);
    }
    THEMES
        .iter()
        .find(|(key, _, palette)| *key == theme && palette.nivarra)
        .map(|(_, _, palette)| *palette)
}

const fn nivarra(
    fg: u32,
    bg: u32,
    accent: u32,
    rule: u32,
    detail: u32,
    selection: [u32; 2],
) -> Palette {
    Palette {
        sent: rgb(selection[0]),
        surface: rgb(selection[1]),
        nivarra: true,
        ..palette(fg, bg, accent, rule, detail, selection[1])
    }
}

fn hex(value: &str) -> Option<Color> {
    let value = value.trim().trim_start_matches('#');
    if value.len() != 6 || !value.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    Some(Color::Rgb {
        r: u8::from_str_radix(&value[..2], 16).ok()?,
        g: u8::from_str_radix(&value[2..4], 16).ok()?,
        b: u8::from_str_radix(&value[4..], 16).ok()?,
    })
}

/// Simple `key = "value"` assignments from a theme file.
fn assignments(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(key, value)| {
            let key = key.trim().trim_matches('"').to_ascii_lowercase();
            let value = value.trim();
            let value = match value.strip_prefix('"') {
                Some(rest) => rest
                    .split_once('"')
                    .map_or(value, |(part, _)| part)
                    .to_owned(),
                None => value.split_whitespace().next().unwrap_or(value).to_owned(),
            };
            (!key.is_empty() && !value.is_empty()).then_some((key, value))
        })
        .collect()
}

fn color_of(entries: &[(String, String)], key: &str) -> Option<Color> {
    entries
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| hex(value))
}

fn env_color(text: &str, key: &str) -> Option<Color> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| hex(value))
}

fn nivarra_pack(
    foreground: Color,
    background: Color,
    accent: Color,
    rule: Color,
    detail: Color,
    sent: Color,
    surface: Color,
) -> Palette {
    Palette {
        foreground,
        background,
        accent,
        rule,
        detail,
        sent,
        surface,
        nivarra: true,
    }
}

/// The active nivarra theme from its installed pack: `current-theme` names
/// the entry and its `colors.toml` carries the full palette.
fn nivarra_colors(home: Option<&Path>) -> Option<Palette> {
    let home = home?;
    let name = std::fs::read_to_string(home.join(".config/nivarra/hypr/current-theme")).ok()?;
    let name = name.trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_')
    {
        return None;
    }
    let mut path = home.join(".local/share/nivarra/niva-themes");
    path.push(name);
    path.push("colors.toml");
    let entries = assignments(&std::fs::read_to_string(path).ok()?);
    let accent = color_of(&entries, "accent")?;
    let foreground = color_of(&entries, "foreground")?;
    let background = color_of(&entries, "background")?;
    Some(nivarra_pack(
        foreground,
        background,
        accent,
        color_of(&entries, "color2").unwrap_or(accent),
        color_of(&entries, "color8").unwrap_or(foreground),
        color_of(&entries, "selection_foreground").unwrap_or(foreground),
        color_of(&entries, "selection_background")
            .or_else(|| color_of(&entries, "selection"))
            .unwrap_or(background),
    ))
}

/// The nivarra environment exported for Hyprland: semantic colors without
/// the selection pair.
fn nivarra_theme_env(home: Option<&Path>) -> Option<Palette> {
    let text = std::fs::read_to_string(home?.join(".config/nivarra/hypr/theme-env")).ok()?;
    let accent = env_color(&text, "ACCENT")?;
    let foreground = env_color(&text, "FOREGROUND")?;
    let background = env_color(&text, "BACKGROUND")?;
    Some(nivarra_pack(
        foreground,
        background,
        accent,
        env_color(&text, "GREEN").unwrap_or(accent),
        env_color(&text, "MUTED").unwrap_or(foreground),
        foreground,
        background,
    ))
}

/// A GTK theme name that matches one of the built-in palettes.
fn gtk_palette(home: Option<&Path>) -> Option<Palette> {
    let home = home?;
    for settings in ["gtk-3.0/settings.ini", "gtk-4.0/settings.ini"] {
        let Ok(text) = std::fs::read_to_string(home.join(".config").join(settings)) else {
            continue;
        };
        let Some((_, name)) = text
            .lines()
            .filter_map(|line| line.split_once('='))
            .find(|(key, _)| *key == "gtk-theme-name")
        else {
            continue;
        };
        let Some(key) = resolve(name) else {
            continue;
        };
        if key != SYSTEM {
            return Some(Palette::named(key));
        }
    }
    None
}

pub const fn rgb(value: u32) -> Color {
    Color::Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

/// Approximate RGB values for the named ANSI colors, so hue math can run on
/// every palette. Unknown colors (Reset, AnsiValue) have no meaningful hue.
fn luminance(color: Color) -> Option<f64> {
    let (r, g, b) = approx_rgb(color)?;
    let linear = |channel: u8| {
        let v = f64::from(channel) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b))
}

/// Preserve the theme's ink when readable. For explicit surfaces, even a
/// terminal-default foreground needs a known contrast against the fill.
pub fn readable(ink: Color, surface: Color) -> Color {
    let Some(bg) = luminance(surface) else {
        return ink;
    };
    if luminance(ink).is_some_and(|fg| (fg.max(bg) + 0.05) >= 4.5 * (fg.min(bg) + 0.05)) {
        return ink;
    }
    if (bg + 0.05).powi(2) >= 0.05 * 1.05 {
        rgb(0)
    } else {
        rgb(0xffffff)
    }
}

fn approx_rgb(color: Color) -> Option<(u8, u8, u8)> {
    match color {
        Color::Rgb { r, g, b } => Some((r, g, b)),
        Color::Black => Some((0x00, 0x00, 0x00)),
        Color::DarkRed => Some((0xcd, 0x00, 0x00)),
        Color::DarkGreen => Some((0x00, 0xcd, 0x00)),
        Color::DarkYellow => Some((0xcd, 0xcd, 0x00)),
        Color::DarkBlue => Some((0x00, 0x00, 0xcd)),
        Color::DarkMagenta => Some((0xcd, 0x00, 0xcd)),
        Color::DarkCyan => Some((0x00, 0xcd, 0xcd)),
        Color::Grey => Some((0xcd, 0xcd, 0xcd)),
        Color::DarkGrey => Some((0x80, 0x80, 0x80)),
        Color::Red => Some((0xff, 0x00, 0x00)),
        Color::Green => Some((0x00, 0xff, 0x00)),
        Color::Yellow => Some((0xff, 0xff, 0x00)),
        Color::Blue => Some((0x00, 0x00, 0xff)),
        Color::Magenta => Some((0xff, 0x00, 0xff)),
        Color::Cyan => Some((0x00, 0xff, 0xff)),
        Color::White => Some((0xff, 0xff, 0xff)),
        _ => None,
    }
}

fn to_hsv(color: (u8, u8, u8)) -> (f64, f64, f64) {
    let (r, g, b) = color;
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let delta = max - r.min(g).min(b);
    let hue = if delta == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / delta % 6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    let saturation = if max == 0.0 { 0.0 } else { delta / max };
    ((hue + 360.0) % 360.0, saturation, max)
}

fn from_hsv(hue: f64, saturation: f64, value: f64) -> (u8, u8, u8) {
    let chroma = value * saturation;
    let sector = (hue / 60.0) % 6.0;
    let second = chroma * (1.0 - ((sector % 2.0) - 1.0).abs());
    let (r, g, b) = match sector as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let base = value - chroma;
    (
        ((r + base) * 255.0).round() as u8,
        ((g + base) * 255.0).round() as u8,
        ((b + base) * 255.0).round() as u8,
    )
}

/// How much color a color actually carries; gray-ish colors sit near zero.
fn chroma(color: (u8, u8, u8)) -> f64 {
    let (_, saturation, value) = to_hsv(color);
    saturation * value
}

/// The color for single-color themes: a soft gold that stands out from the
/// accent without shouting. Dimmed on light backgrounds to stay readable.
fn standout(light_background: bool) -> Color {
    let (r, g, b) = from_hsv(42.0, 0.55, if light_background { 0.6 } else { 0.88 });
    Color::Rgb { r, g, b }
}

#[cfg(test)]
pub(crate) fn test_palette(name: &str) -> Palette {
    // Test the palette itself even when the test runner sets NO_COLOR.
    THEMES.iter().find(|(key, _, _)| *key == name).unwrap().2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_code_uses_the_second_theme_color_when_it_has_chroma() {
        for theme in [
            "catppuccin",
            "dracula",
            "monokai",
            "tokyo-night",
            "nord",
            "kanagawa",
            "gruvbox",
            "retro-82",
            "hackerman",
            "matrix",
        ] {
            let palette = test_palette(theme);
            assert_eq!(palette.inline_code(), palette.rule, "{theme}");
        }
    }

    #[test]
    fn inline_code_uses_soft_gold_for_single_color_themes() {
        for theme in ["solitude", "vantablack", "ethereal"] {
            let palette = test_palette(theme);
            assert_eq!(palette.inline_code(), standout(false), "{theme}");
        }
        // Light themes dim the gold so it stays readable on the page.
        assert_eq!(test_palette("vantawhite").inline_code(), standout(true));
    }

    #[test]
    fn vantawhite_accepts_previous_settings() {
        for name in ["Vantawhite", "vantawhit", "white"] {
            assert_eq!(super::resolve(name), Some("vantawhite"));
        }
        assert_eq!(Palette::fallback(Color::Reset).inline_code(), Color::Reset);
    }

    #[test]
    fn notification_and_prompt_contrast() {
        let system = Palette::system();
        for palette in THEMES
            .iter()
            .map(|(_, _, palette)| *palette)
            .chain([system, Palette::fallback(Color::DarkGrey)])
        {
            let Some(bg) = luminance(palette.surface) else {
                continue;
            };
            for color in [
                palette.sent,
                palette.foreground,
                palette.surface,
                Color::Reset,
            ] {
                let fg = luminance(readable(color, palette.surface)).unwrap();
                assert!((fg.max(bg) + 0.05) / (fg.min(bg) + 0.05) >= 4.5);
            }
        }
        assert_eq!(readable(Color::Reset, Color::Reset), Color::Reset);
    }

    #[test]
    fn panel_pair_keeps_both_sides_distinct_on_every_theme() {
        for (name, _, palette) in THEMES {
            let (label, value) = palette.panel_pair();
            if label == Color::Reset || value == Color::Reset {
                continue; // Monochrome palettes cannot promise color.
            }
            let (Some(a), Some(b)) = (approx_rgb(label), approx_rgb(value)) else {
                continue;
            };
            let (ha, sa, va) = to_hsv(a);
            let (hb, sb, vb) = to_hsv(b);
            let gap = ((ha - hb + 360.0) % 360.0).min((hb - ha + 360.0) % 360.0);
            let one_colorless = (sa * va < 0.15) != (sb * vb < 0.15);
            assert!(
                one_colorless || gap >= 40.0,
                "{name}: {label:?} vs {value:?}"
            );
        }
    }

    #[test]
    fn status_colors_stay_distinct_on_every_theme() {
        for (name, _, palette) in THEMES {
            let (ok, warn, neutral) = palette.status_colors();
            if ok == Color::Reset || warn == Color::Reset {
                continue; // Monochrome palettes cannot promise color.
            }
            let hues = [ok, warn]
                .into_iter()
                .map(|color| {
                    let (r, g, b) = approx_rgb(color).expect("status colors are rgb");
                    let (hue, saturation, value) = to_hsv((r, g, b));
                    assert!(
                        saturation * value >= 0.15,
                        "{name}: {color:?} reads gray-ish"
                    );
                    hue
                })
                .collect::<Vec<_>>();
            let gap =
                ((hues[0] - hues[1] + 360.0) % 360.0).min((hues[1] - hues[0] + 360.0) % 360.0);
            assert!(gap >= 40.0, "{name}: hues {hues:?} sit too close");
            assert_ne!(neutral, ok, "{name}");
            assert_ne!(neutral, warn, "{name}");
        }
        // A colorless terminal keeps every state monochrome.
        assert_eq!(
            Palette::fallback(Color::Reset).status_colors(),
            (Color::Reset, Color::Reset, Color::Reset)
        );
    }

    fn temp_home(name: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("eirene-system-{name}"));
        let _ = std::fs::remove_dir_all(&home);
        home
    }

    #[test]
    fn system_uses_solitude_selection_for_sent_messages() {
        let home = temp_home("solitude");
        let hypr = home.join(".config/nivarra/hypr");
        let pack = home.join(".local/share/nivarra/niva-themes/solitude");
        std::fs::create_dir_all(&hypr).unwrap();
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(hypr.join("current-theme"), "solitude\n").unwrap();
        std::fs::write(
            pack.join("colors.toml"),
            r##"accent = "#798186"
background = "#101315"
foreground = "#cacccc"
selection = "#343d41"
"##,
        )
        .unwrap();
        let palette = Palette::system_under(Some(&home));
        assert_eq!(palette.surface, rgb(0x343d41));
        assert_ne!(palette.surface, palette.background);
        assert_eq!(palette.sent, rgb(0xcacccc));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn system_theme_follows_a_nivarra_pack() {
        let home = temp_home("pack");
        let hypr = home.join(".config/nivarra/hypr");
        std::fs::create_dir_all(&hypr).unwrap();
        std::fs::write(hypr.join("current-theme"), " hackerman \n").unwrap();
        let pack = home.join(".local/share/nivarra/niva-themes/hackerman");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(
            pack.join("colors.toml"),
            r##"accent = "#82FB9C"
cursor = "#ddf7ff"
foreground = "#ddf7ff"
background = "#0B0C16"
selection_foreground = "#0B0C16"
selection = "#333333"
selection_background = "#ddf7ff"
color2 = "#4fe88f"
color8 = "#6a6e95"
"##,
        )
        .unwrap();
        let palette = Palette::system_under(Some(&home));
        assert_eq!(palette.accent, rgb(0x82fb9c));
        assert_eq!(palette.foreground, rgb(0xddf7ff));
        assert_eq!(palette.background, rgb(0x0b0c16));
        assert_eq!(palette.rule, rgb(0x4fe88f));
        assert_eq!(palette.detail, rgb(0x6a6e95));
        assert_eq!(palette.sent, rgb(0x0b0c16));
        assert_eq!(palette.surface, rgb(0xddf7ff));
        assert!(palette.nivarra);
        // A pointer to a missing theme falls back to the exported environment.
        std::fs::write(hypr.join("current-theme"), "missing\n").unwrap();
        std::fs::write(
            hypr.join("theme-env"),
            "ACCENT=#82FB9C\nBORDER_ACTIVE=#82FB9C\nFOREGROUND=#ddf7ff\nBACKGROUND=#0B0C16\nMUTED=#6a6e95\nGREEN=#4fe88f\nMODE=dark\nWALLPAPER=/tmp/x.jpg\n",
        )
        .unwrap();
        let palette = Palette::system_under(Some(&home));
        assert_eq!(palette.accent, rgb(0x82fb9c));
        assert_eq!(palette.rule, rgb(0x4fe88f));
        assert_eq!(palette.detail, rgb(0x6a6e95));
        assert_eq!(palette.surface, palette.background);
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn system_theme_reads_a_matching_gtk_theme() {
        let home = temp_home("gtk");
        let settings = home.join(".config/gtk-3.0");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(
            settings.join("settings.ini"),
            "[Settings]\ngtk-theme-name=Dracula\ngtk-application-prefer-dark-theme=1\n",
        )
        .unwrap();
        assert_eq!(
            Palette::system_under(Some(&home)),
            Palette::named("dracula")
        );
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn system_theme_falls_back_to_terminal_colors() {
        let home = temp_home("empty");
        let palette = Palette::system_under(Some(&home));
        assert_eq!(palette, Palette::fallback(Color::DarkGrey));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn system_theme_is_listed_and_aliasable() {
        assert_eq!(resolve("system"), Some("system"));
        assert_eq!(resolve("auto"), Some("system"));
        assert_eq!(resolve("Desktop"), Some("system"));
        assert!(
            THEMES
                .iter()
                .any(|(key, label, _)| *key == "system" && *label == "System")
        );
        assert!(!description("system").is_empty());
    }

    #[test]
    fn single_hue_themes_take_the_complement() {
        // Hackerman labels in green; its values must leave the green behind.
        let palette = test_palette("hackerman");
        let (label, value) = palette.panel_pair();
        assert_eq!(label, palette.reply_accent(), "labels keep the accent");
        let (ha, _, _) = to_hsv(approx_rgb(label).expect("accent rgb"));
        let (hb, _, _) = to_hsv(approx_rgb(value).expect("value rgb"));
        let gap = ((ha - hb + 360.0) % 360.0).min((hb - ha + 360.0) % 360.0);
        assert!(
            gap >= 120.0,
            "hackerman values must not stay green: {value:?}"
        );
        // Colorless palettes stay colorless.
        assert_eq!(
            Palette::fallback(Color::Reset).panel_pair(),
            (Color::Reset, Color::Reset)
        );
    }
}
