use crossterm::style::Color;

#[derive(Clone, Copy, PartialEq, Eq)]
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
        "vantawhit",
        "Vantawhit",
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
        "white" => return Some("vantawhit"),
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

    pub fn inline_code(self) -> Color {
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

    pub fn inline_code_background(self) -> Color {
        match (self.background, self.detail) {
            (Color::Reset, Color::Reset) => Color::Reset,
            (Color::Reset, _) if self.light_background() => rgb(0xe4e9ed),
            (Color::Reset, _) => rgb(0x30343a),
            _ => self.blended_text(18),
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
        THEMES.iter().find(|(key, _, _)| *key == theme).map_or_else(
            || Self::fallback(Color::DarkGrey),
            |(_, _, palette)| *palette,
        )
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

pub const fn rgb(value: u32) -> Color {
    Color::Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}
