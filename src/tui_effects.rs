use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Effect {
    Ignite,
    Ripple,
    Glitch,
    Rain,
    Assemble,
    Scan,
}

impl Effect {
    pub fn next(self) -> Self {
        match self {
            Self::Ignite => Self::Ripple,
            Self::Ripple => Self::Glitch,
            Self::Glitch => Self::Rain,
            Self::Rain => Self::Assemble,
            Self::Assemble => Self::Scan,
            Self::Scan => Self::Ignite,
        }
    }

    pub fn span(self) -> usize {
        match self {
            Self::Ignite | Self::Scan => 60,
            Self::Glitch | Self::Assemble => 66,
            Self::Ripple => 72,
            Self::Rain => 96,
        }
    }

    pub fn frame(self, art: &str, tick: usize) -> Vec<Vec<(char, f64)>> {
        let lines: Vec<_> = art.lines().collect();
        let h = lines.len();
        let w = lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0);
        let source: Vec<Vec<_>> = lines
            .iter()
            .map(|line| line.chars().chain(std::iter::repeat(' ')).take(w).collect())
            .collect();
        let mut result = vec![vec![(' ', 0.0); w]; h];
        let time = tick as f64 / self.span() as f64;
        for (r, line) in source.iter().enumerate() {
            for (c, &glyph) in line.iter().enumerate() {
                let x = c as f64;
                let y = r as f64;
                let (glyph, heat) = match self {
                    Self::Ignite => {
                        let behind = time * (w + 2 * h + 16) as f64 - x - 2.0 * y;
                        let heat = if behind < 0.0 {
                            0.0
                        } else if behind < 4.0 {
                            1.0
                        } else {
                            (0.95 - (behind - 4.0) / 18.0 + noise(&[r, c, tick / 3]) * 0.3)
                                .clamp(0.3, 1.0)
                        };
                        (glyph, heat)
                    }
                    Self::Ripple => {
                        let middle = (h - 1) as f64 / 2.0;
                        let centre = (w - 1) as f64 / 2.0;
                        let peak = (centre * 0.5).hypot(middle) + 3.0;
                        let lead = time * peak * 2.1;
                        let away = ((x - centre) * 0.5).hypot(y - middle);
                        let level = [lead, lead - peak * 0.6, lead - peak * 1.15]
                            .into_iter()
                            .filter(|ring| *ring >= 0.0)
                            .map(|ring| (1.0 - (away - ring).abs() / 2.4).max(0.0).powf(0.7))
                            .fold(0.0_f64, f64::max);
                        (glyph, 0.2 + level * 0.8)
                    }
                    Self::Glitch => {
                        let window = tick / 3;
                        if window.is_multiple_of(4) && tick < self.span() - 6 {
                            let shear = (noise(&[r, window, 5]) * 9.0) as isize - 4;
                            if shear.abs() < 2 {
                                (glyph, 0.4)
                            } else {
                                let sc = (c as isize - shear).rem_euclid(w as isize) as usize;
                                let mut glyph = source[r][sc];
                                if glyph != ' ' && noise(&[r, c, window, 9]) > 0.82 {
                                    glyph = symbol("▚▞▐▌▄▀▓▒", noise(&[c, window]));
                                }
                                (glyph, if shear.abs() > 2 { 1.0 } else { 0.7 })
                            }
                        } else {
                            (glyph, (1.0 - (tick % 12) as f64 / 12.0).clamp(0.25, 0.55))
                        }
                    }
                    Self::Rain => {
                        let seed = (noise(&[c, 3]) * 1000.0) as usize;
                        let trail = 4 + seed % 5;
                        let head = (tick * (2 + seed % 3) / 3) as isize - (seed % 23) as isize;
                        let step = head - r as isize;
                        let fade = if time > 0.7 {
                            ((1.0 - time) / 0.3).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        let level = if (0..trail as isize).contains(&step) {
                            (1.0 - step as f64 / trail as f64) * fade
                        } else {
                            0.0
                        };
                        if glyph == ' ' && level > 0.25 {
                            (
                                "01╎╏┆┊".chars().nth((seed + r) % 6).unwrap_or(' '),
                                level * 0.8,
                            )
                        } else {
                            (glyph, level.max(0.22))
                        }
                    }
                    Self::Assemble if glyph != ' ' => {
                        let wait =
                            x / w.saturating_sub(1).max(1) as f64 * 0.3 + noise(&[r, c, 1]) * 0.18;
                        let moment = ((time - wait) / (1.0 - wait).max(0.05)).clamp(0.0, 1.0);
                        let eased = 1.0 - (1.0 - moment).powi(3);
                        let from_y = (noise(&[r, c, 2]) * h as f64).floor();
                        let from_x = (noise(&[r, c, 3]) * w as f64).floor();
                        let target_y = (from_y + (y - from_y) * eased).round_ties_even() as usize;
                        let target_x = (from_x + (x - from_x) * eased).round_ties_even() as usize;
                        if let Some((dy, dx)) =
                            slot(&result, target_y.min(h - 1), target_x.min(w - 1))
                        {
                            result[dy][dx] = (glyph, (1.0 - eased * 0.8).clamp(0.2, 1.0));
                        }
                        continue;
                    }
                    Self::Assemble => continue,
                    Self::Scan => {
                        let ahead = x - (time * (w + 8) as f64 - 4.0);
                        if ahead > 1.5 {
                            let glyph = if glyph != ' ' && noise(&[r, c, tick / 2]) > 0.35 {
                                symbol("░▒▓", noise(&[r, c, tick / 2, 7]))
                            } else {
                                glyph
                            };
                            (glyph, 0.1)
                        } else if ahead > -1.5 {
                            (if glyph == ' ' { '│' } else { glyph }, 1.0)
                        } else {
                            (glyph, (0.75 + ahead / 10.0).clamp(0.35, 0.75))
                        }
                    }
                };
                result[r][c] = (glyph, heat);
            }
        }
        result
    }
}

fn symbol(glyphs: &str, position: f64) -> char {
    glyphs
        .chars()
        .nth((position * glyphs.chars().count() as f64) as usize)
        .unwrap_or_else(|| glyphs.chars().next_back().expect("nonempty glyph set"))
}

fn slot(grid: &[Vec<(char, f64)>], row: usize, column: usize) -> Option<(usize, usize)> {
    let h = grid.len();
    let w = grid[0].len();
    if grid[row][column].0 == ' ' {
        return Some((row, column));
    }
    for reach in 1..h + w {
        for (y, line) in grid
            .iter()
            .enumerate()
            .take((row + reach + 1).min(h))
            .skip(row.saturating_sub(reach))
        {
            for x in [
                column.checked_sub(reach),
                (column + reach < w).then_some(column + reach),
            ]
            .into_iter()
            .flatten()
            {
                if line[x].0 == ' ' {
                    return Some((y, x));
                }
            }
        }
        for y in [
            row.checked_sub(reach),
            (row + reach < h).then_some(row + reach),
        ]
        .into_iter()
        .flatten()
        {
            for (x, cell) in grid[y]
                .iter()
                .enumerate()
                .take((column + reach + 1).min(w))
                .skip(column.saturating_sub(reach))
            {
                if cell.0 == ' ' {
                    return Some((y, x));
                }
            }
        }
    }
    None
}

fn noise(seed: &[usize]) -> f64 {
    let hash = seed.iter().fold(2_166_136_261_u32, |hash, value| {
        (hash ^ *value as u32).wrapping_mul(16_777_619)
    });
    f64::from((hash >> 8) & 0xffff) / 65_535.0
}

struct Flake {
    x: f64,
    y: f64,
    speed: f64,
    phase: f64,
}

pub struct Snow {
    started: Instant,
    flakes: [Flake; 45],
}

impl Snow {
    pub fn new() -> Self {
        let mut state = uuid::Uuid::new_v4().as_u64_pair().0;
        let mut random = || {
            state = state.wrapping_add(0x9e3779b97f4a7c15);
            let mut bits = state;
            bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d049bb133111eb);
            ((bits ^ (bits >> 31)) >> 11) as f64 / (1_u64 << 53) as f64
        };
        Self {
            started: Instant::now(),
            flakes: std::array::from_fn(|_| Flake {
                x: random(),
                y: random(),
                speed: 1.0 + random(),
                phase: random() * std::f64::consts::TAU,
            }),
        }
    }

    pub fn rows(&self, width: usize, height: usize, ascii: bool) -> Vec<String> {
        self.rows_at(self.started.elapsed().as_secs_f64(), width, height, ascii)
    }

    pub fn positions(
        &self,
        width: usize,
        height: usize,
        cell: (u16, u16),
    ) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.positions_at(
            self.started.elapsed().as_secs_f64(),
            width,
            height,
            usize::from(cell.0),
            usize::from(cell.1),
        )
    }

    fn positions_at(
        &self,
        elapsed: f64,
        width: usize,
        height: usize,
        scale_x: usize,
        scale_y: usize,
    ) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        let count = (width * height / 100).clamp(1, self.flakes.len());
        self.flakes[..count]
            .iter()
            .enumerate()
            .filter_map(move |(index, flake)| {
                let drift = 0.6 * (elapsed * 0.35 + flake.phase).sin();
                let x = ((flake.x * width as f64 + drift) * scale_x as f64).floor() as isize;
                let y = ((elapsed * flake.speed - flake.y * height as f64) * scale_y as f64).floor()
                    as isize;
                (y >= 0).then(|| {
                    (
                        index,
                        x.rem_euclid((width * scale_x) as isize) as usize,
                        y as usize % (height * scale_y),
                    )
                })
            })
    }

    fn rows_at(&self, elapsed: f64, width: usize, height: usize, ascii: bool) -> Vec<String> {
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let mut grid = vec![vec![0_u8; width]; height];
        let dot_bits = [[1, 8], [2, 16], [4, 32], [64, 128]];
        for (_, x, y) in self.positions_at(elapsed, width, height, 2, 4) {
            grid[y / 4][x / 2] |= dot_bits[y % 4][x % 2];
        }
        grid.into_iter()
            .map(|line| {
                line.into_iter()
                    .map(|dots| match dots {
                        0 => ' ',
                        _ if ascii => '.',
                        _ => char::from_u32(0x2800 + u32::from(dots)).expect("braille"),
                    })
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }
}

#[cfg(test)]
mod snow_tests {
    use super::{Flake, Snow};
    use std::time::Instant;

    #[test]
    fn snow_moves_through_four_subrows_before_advancing_a_cell() {
        let snow = Snow {
            started: Instant::now(),
            flakes: std::array::from_fn(|_| Flake {
                x: 0.05,
                y: 0.0,
                speed: 1.0,
                phase: 0.0,
            }),
        };
        for (elapsed, glyph) in [(0.0, "⠁"), (0.25, "⠂"), (0.5, "⠄"), (0.75, "⡀")] {
            assert_eq!(snow.rows_at(elapsed, 2, 2, false), [glyph, ""]);
            assert_eq!(snow.rows_at(elapsed, 2, 2, true), [".", ""]);
        }
        assert_eq!(snow.rows_at(1.0, 2, 2, false), ["", "⠁"]);
        assert_eq!(snow.rows_at(1.0, 2, 2, true), ["", "."]);
    }
}
