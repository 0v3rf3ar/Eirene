use base64::{Engine as _, engine::general_purpose::STANDARD};
use crossterm::style::Color;
use fontdue::{Font, FontSettings};
use std::io::{self, Write};
use std::sync::LazyLock;

static FONT: LazyLock<Option<Font>> = LazyLock::new(|| {
    Font::from_bytes(
        include_bytes!("../assets/fonts/JetBrainsMono.ttf").as_slice(),
        FontSettings::default(),
    )
    .ok()
});

#[derive(Clone, PartialEq, Eq)]
pub struct Region {
    pub row: u16,
    pub column: u16,
    pub columns: usize,
    pub cell: (u16, u16),
    pub foreground: Color,
    pub background: Color,
}

pub struct Marquee {
    region: Region,
    image: Option<String>,
    id: u32,
    painted: Option<usize>,
}

impl Marquee {
    pub fn new(region: Region, text: &str) -> Option<Self> {
        let Color::Rgb { r, g, b } = region.foreground else {
            return None;
        };
        let ink = [r, g, b];
        let Color::Rgb { r, g, b } = region.background else {
            return None;
        };
        let paper = [r, g, b];
        let font = FONT.as_ref()?;
        // Use the ordinary terminal renderer when text needs shaping or font fallback.
        if !text.chars().all(|ch| {
            (ch.is_ascii_graphic() || " ‘’“”…–—".contains(ch))
                && crate::terminal_cells::width(ch) == 1
                && font.has_glyph(ch)
        }) {
            return None;
        }
        let cell_width = usize::from(region.cell.0);
        let height = usize::from(region.cell.1);
        let width = text.chars().count().checked_mul(cell_width)?;
        if width > 16_384 || width <= region.columns * cell_width {
            return None;
        }
        let line = font.horizontal_line_metrics(1.0)?;
        let advance = font.metrics('M', 1.0).advance_width;
        let size = (cell_width as f32 / advance).min(height as f32 / line.new_line_size);
        let line = font.horizontal_line_metrics(size)?;
        let baseline = ((height as f32 - line.new_line_size) / 2.0 + line.ascent).round() as isize;
        let mut pixels = paper.repeat(width * height);
        for (index, ch) in text.chars().enumerate() {
            let (glyph, mask) = font.rasterize(ch, size);
            let left = (index * cell_width) as isize + glyph.xmin as isize;
            let top = baseline - glyph.ymin as isize - glyph.height as isize;
            for (y, scanline) in mask.chunks(glyph.width.max(1)).enumerate() {
                let row = top + y as isize;
                if !(0..height as isize).contains(&row) {
                    continue;
                }
                for (x, &alpha) in scanline.iter().enumerate() {
                    let column = left + x as isize;
                    if !(0..width as isize).contains(&column) || alpha == 0 {
                        continue;
                    }
                    let pixel = (row as usize * width + column as usize) * 3;
                    let alpha = u16::from(alpha);
                    for channel in 0..3 {
                        pixels[pixel + channel] = ((u16::from(ink[channel]) * alpha
                            + u16::from(paper[channel]) * (255 - alpha)
                            + 127)
                            / 255) as u8;
                    }
                }
            }
        }
        let mut encoded = Vec::new();
        let mut encoder = png::Encoder::new(&mut encoded, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .write_header()
            .ok()?
            .write_image_data(&pixels)
            .ok()?;

        let id = (uuid::Uuid::new_v4().as_u128() >> 96) as u32 | 0x8000_0000;
        Some(Self {
            region,
            image: Some(STANDARD.encode(encoded)),
            id,
            painted: None,
        })
    }

    pub fn pixels_per_cell(&self) -> u32 {
        u32::from(self.region.cell.0)
    }

    pub fn needs_paint(&self, offset: usize) -> bool {
        offset > 0 && self.painted != Some(offset)
    }

    pub fn paint(&mut self, offset: usize, output: &mut impl Write) -> io::Result<()> {
        if !self.needs_paint(offset) {
            return Ok(());
        }
        let id = self.id;
        self.painted = Some(offset);
        if let Some(data) = self.image.take() {
            for (index, chunk) in data.as_bytes().chunks(4096).enumerate() {
                let more = u8::from((index + 1) * 4096 < data.len());
                if index == 0 {
                    write!(output, "\x1b_Ga=t,f=100,i={id},q=2,m={more};")?;
                } else {
                    write!(output, "\x1b_Gm={more};")?;
                }
                output.write_all(chunk)?;
                output.write_all(b"\x1b\\")?;
            }
        }
        let Region {
            row,
            column,
            columns,
            cell,
            ..
        } = self.region;
        let width = columns * usize::from(cell.0);
        write!(
            output,
            "\x1b7\x1b[{};{}H\x1b_Ga=p,i={id},p=1,x={offset},w={width},h={},c={columns},r=1,z=1,C=1,q=2\x1b\\\x1b8",
            row + 1,
            column + 1,
            cell.1,
        )
    }

    pub fn clear(&mut self, output: &mut impl Write) -> io::Result<()> {
        if self.painted.take().is_some() {
            write!(output, "\x1b_Ga=d,d=I,i={},q=2\x1b\\", self.id)?;
        }
        Ok(())
    }
}

impl Drop for Marquee {
    fn drop(&mut self) {
        if self.painted.is_some() {
            let mut output = io::stdout().lock();
            let _ = self.clear(&mut output).and_then(|_| output.flush());
        }
    }
}
