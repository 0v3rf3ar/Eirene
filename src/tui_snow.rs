use crate::tui_effects::Snow;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use crossterm::style::Color;
use std::io::{self, Write};

pub fn december() -> bool {
    crate::local_time::local_time(std::time::SystemTime::now())
        .is_ok_and(|local| local.tm_mon == 11)
}

#[derive(Clone, Copy, Default)]
pub enum SnowMode {
    #[default]
    Automatic,
    Off,
    December,
    Debug,
}

impl SnowMode {
    pub fn enabled(self, december: bool, automatic: bool) -> bool {
        match self {
            Self::Automatic => december && automatic,
            Self::Off => false,
            Self::December => december,
            Self::Debug => true,
        }
    }

    pub fn toggle(&mut self, args: &str, december: bool, seasonal: bool) {
        let debug = args.eq_ignore_ascii_case("debug");
        if !debug && (!december || !args.is_empty()) {
            return;
        }
        *self = if self.enabled(december, seasonal) {
            Self::Off
        } else if debug {
            Self::Debug
        } else {
            Self::December
        };
    }
}

const SIDE: usize = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FlakePlacement {
    index: usize,
    row: usize,
    column: usize,
    x: usize,
    y: usize,
    sprite: usize,
    size: usize,
}

pub fn placements(
    snow: &Snow,
    top: usize,
    columns: usize,
    rows: usize,
    cell: (u16, u16),
) -> Vec<FlakePlacement> {
    let (width, height) = (usize::from(cell.0), usize::from(cell.1));
    snow.positions(columns, rows, cell)
        .filter_map(|(index, x, y)| {
            let sprite = index % 3;
            let size = 3 + 2 * sprite;
            (x + size <= columns * width && y + size <= rows * height).then_some(FlakePlacement {
                index,
                row: top + y / height,
                column: 1 + x / width,
                x: x % width,
                y: y % height,
                sprite,
                size,
            })
        })
        .collect()
}

pub type SixelRows = std::collections::BTreeMap<usize, String>;

// Sixel has no placement IDs. Split sprites across cell boundaries so the
// normal row diff can erase moving flakes without clearing adjacent rows.
pub fn sixel_rows(flakes: &[FlakePlacement], cell: (u16, u16), tint: [u8; 3]) -> SixelRows {
    use std::fmt::Write as _;
    let (width, height) = (usize::from(cell.0), usize::from(cell.1));
    let mut cells = std::collections::BTreeMap::new();
    let sprites = atlas(tint);
    for flake in flakes {
        for dy in 0..flake.size {
            for dx in 0..flake.size {
                let src = ((dy * 3 + flake.sprite) * SIDE + dx) * 4;
                // Sixel transparency is binary. Keep the arms of small flakes.
                if sprites[src + 3] < 78 {
                    continue;
                }
                let x = flake.x + dx;
                let y = flake.y + dy;
                let key = (flake.row + y / height, flake.column + x / width);
                let pixels = cells
                    .entry(key)
                    .or_insert_with(|| vec![0; width * height * 4]);
                let offset = ((y % height) * width + x % width) * 4;
                pixels[offset..offset + 3].copy_from_slice(&tint);
                pixels[offset + 3] = 255;
            }
        }
    }
    let mut rows = SixelRows::new();
    for ((row, column), pixels) in cells {
        let line = rows.entry(row).or_default();
        let _ = write!(line, "\x1b[{};{}H", row + 1, column + 1);
        line.push_str(&crate::tui_companion::encode_sixel(
            &pixels, width, height, width, height,
        ));
    }
    rows
}

pub fn tint(accent: Color, background: Color) -> [u8; 3] {
    if let Color::Rgb { r, g, b } = accent {
        return [r, g, b];
    }
    if matches!(background, Color::Rgb { r, g, b }
        if 299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) > 160_000)
    {
        [55, 85, 115]
    } else {
        [221, 237, 255]
    }
}

pub fn dot_color(palette: crate::tui_theme::Palette) -> Color {
    if palette.accent == Color::Reset && palette.detail == Color::Reset {
        return Color::Reset;
    }
    let [r, g, b] = tint(palette.accent, palette.background);
    Color::Rgb { r, g, b }
}

#[derive(Default)]
pub struct SnowSprites {
    id: Option<u32>,
    tint: [u8; 3],
    placements: Vec<FlakePlacement>,
}

impl SnowSprites {
    pub fn paint(
        &mut self,
        next: &[FlakePlacement],
        tint: [u8; 3],
        output: &mut impl Write,
    ) -> io::Result<()> {
        if self.tint != tint {
            self.clear(output)?;
            self.tint = tint;
        }
        if self.placements == next {
            return Ok(());
        }
        if next.is_empty() {
            return self.clear(output);
        }
        let id = match self.id {
            Some(id) => id,
            None => {
                let id = (uuid::Uuid::new_v4().as_u128() >> 96) as u32 | 0x8000_0000;
                self.id = Some(id);
                let atlas = atlas(tint);
                write!(
                    output,
                    "\x1b_Ga=t,f=32,s={},v={SIDE},i={id},q=2;{}\x1b\\",
                    SIDE * 3,
                    STANDARD.encode(atlas),
                )?;
                id
            }
        };
        output.write_all(b"\x1b7")?;
        for old in &self.placements {
            if !next.iter().any(|flake| flake.index == old.index) {
                write!(output, "\x1b_Ga=d,d=i,i={id},p={},q=2\x1b\\", old.index + 1)?;
            }
        }
        for flake in next {
            if !self.placements.contains(flake) {
                write!(
                    output,
                    "\x1b[{};{}H\x1b_Ga=p,i={id},p={},x={},w={},h={},X={},Y={},z=0,C=1,q=2\x1b\\",
                    flake.row + 1,
                    flake.column + 1,
                    flake.index + 1,
                    flake.sprite * SIDE,
                    flake.size,
                    flake.size,
                    flake.x,
                    flake.y,
                )?;
            }
        }
        self.placements.clear();
        self.placements.extend_from_slice(next);
        output.write_all(b"\x1b8")
    }

    pub fn clear(&mut self, output: &mut impl Write) -> io::Result<()> {
        self.placements.clear();
        if let Some(id) = self.id.take() {
            write!(output, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
        }
        Ok(())
    }
}

impl Drop for SnowSprites {
    fn drop(&mut self) {
        if self.id.is_some() {
            let mut output = io::stdout().lock();
            let _ = self.clear(&mut output).and_then(|_| output.flush());
        }
    }
}

fn atlas([r, g, b]: [u8; 3]) -> [u8; SIDE * SIDE * 3 * 4] {
    let mut pixels = [0; SIDE * SIDE * 3 * 4];
    for sprite in 0_usize..3 {
        let radius = sprite + 1;
        for y in 0..=2 * radius {
            for x in 0..=2 * radius {
                let dx = x.abs_diff(radius);
                let dy = y.abs_diff(radius);
                let alpha = match (dx, dy) {
                    (0, 0) => 215,
                    (0, n) | (n, 0) if n < radius => 155,
                    (0, _) | (_, 0) => 85,
                    (1, 1) if radius > 1 => 78,
                    (2, 2) if radius == 3 => 42,
                    _ => 0,
                };
                let pixel = ((y * 3 + sprite) * SIDE + x) * 4;
                pixels[pixel..pixel + 4].copy_from_slice(&[r, g, b, alpha]);
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_debug_can_enable_snow_outside_december() {
        let mut mode = SnowMode::default();
        assert!(mode.enabled(true, true));
        assert!(!mode.enabled(false, true));
        mode.toggle("", true, false);
        assert!(mode.enabled(true, false));
        assert!(!mode.enabled(false, true));
        for args in ["", "debug extra", "on"] {
            mode.toggle(args, false, true);
            assert!(!mode.enabled(false, true));
        }
        mode.toggle("debug", false, false);
        assert!(mode.enabled(false, false));
        mode.toggle("", false, true);
        assert!(mode.enabled(false, true));
        mode.toggle("debug", false, false);
        assert!(!mode.enabled(false, true));
    }

    #[test]
    fn sixel_tracks_pixel_offsets_and_splits_at_cell_edges() {
        let flake = FlakePlacement {
            index: 0,
            row: 3,
            column: 2,
            x: 1,
            y: 1,
            sprite: 0,
            size: 3,
        };
        let draw = |flakes: &[FlakePlacement]| sixel_rows(flakes, (8, 16), [128, 255, 0]);
        let first = draw(&[flake]);
        assert!(first[&3].starts_with("\x1b[4;3H\x1bP0;1;0q"));
        assert_ne!(first, draw(&[FlakePlacement { y: 2, ..flake }]));
        let edge = FlakePlacement {
            x: 7,
            y: 15,
            ..flake
        };
        let split = draw(&[edge]);
        assert_eq!(split.len(), 2);
        assert!(split[&3].contains("\x1b[4;4H"));
        assert!(split[&4].contains("\x1b[5;3H"));
        assert!(split[&4].contains("\x1b[5;4H"));
        assert_eq!(split, draw(&[edge, edge]));
        assert!(draw(&[]).is_empty());
    }

    #[test]
    fn snow_dots_follow_theme_accents_and_respect_monochrome() {
        for &(name, _, palette) in crate::tui_theme::THEMES {
            let expected = match palette.accent {
                Color::Reset => Color::Rgb {
                    r: 221,
                    g: 237,
                    b: 255,
                },
                accent => accent,
            };
            assert_eq!(dot_color(palette), expected, "{name}");
        }
        let mut monochrome = crate::tui_theme::THEMES[0].2;
        monochrome.accent = Color::Reset;
        monochrome.detail = Color::Reset;
        assert_eq!(dot_color(monochrome), Color::Reset);
    }
}
