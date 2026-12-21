//! A single row of bottom-aligned microphone peaks.
use crate::tui_companion::{encode_sixel, write_terminal};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::fmt::Write as _;
use std::io::{self, Write};

const IMAGE: u32 = 0x454b01;

#[derive(PartialEq)]
pub(crate) struct Wave {
    pub row: u16,
    pub column: u16,
    pub levels: Vec<u8>,
    pub cell: (u16, u16),
    pub sixel: bool,
    pub rgb: [u8; 3],
}

pub(crate) fn text(levels: &[u8]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    levels
        .iter()
        .map(|&level| BARS[(usize::from(level) * 7 + 127) / 255])
        .collect()
}

impl Wave {
    fn pixels(&self) -> (usize, usize, Vec<u8>) {
        let (cw, ch) = self.cell;
        let width = self.levels.len() * usize::from(cw);
        let height = usize::from(ch);
        let mut pixels = vec![0; width * height * 4];
        let [r, g, b] = self.rgb;
        for (i, &level) in self.levels.iter().enumerate() {
            // Same 1/8 to full-cell range as Unicode, with a fractional top edge.
            let bar = height as f32 * (1.0 + 7.0 * f32::from(level) / 255.0) / 8.0;
            for y in 0..height {
                let coverage = (bar - (height - y - 1) as f32).clamp(0., 1.);
                let start = 4 * (y * width + i * usize::from(cw));
                for pixel in pixels[start..start + 4 * usize::from(cw)].chunks_exact_mut(4) {
                    pixel.copy_from_slice(&[r, g, b, (coverage * 255.).round() as u8]);
                }
            }
        }
        (width, height, pixels)
    }

    pub fn clear(&self, out: &mut impl Write) -> io::Result<()> {
        if !self.sixel {
            write_terminal(out, &format!("\x1b_Ga=d,d=I,i={IMAGE},q=2\x1b\\"))?;
        }
        Ok(())
    }

    pub fn paint(&self, out: &mut impl Write) -> io::Result<()> {
        let (w, h, pixels) = self.pixels();
        let mut seq = format!("\x1b7\x1b[{};{}H", self.row + 1, self.column + 1);
        if self.sixel {
            seq.push_str(&encode_sixel(&pixels, w, h, w, h));
        } else {
            let mut png = Vec::new();
            let mut encoder = png::Encoder::new(&mut png, w as u32, h as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.write_header()?.write_image_data(&pixels)?;
            let data = STANDARD.encode(png);
            for (i, chunk) in data.as_bytes().chunks(4096).enumerate() {
                seq.push_str("\x1b_G");
                if i == 0 {
                    let _ = write!(
                        seq,
                        "a=T,f=100,i={IMAGE},c={},r=1,C=1,q=2,",
                        self.levels.len()
                    );
                }
                let more = usize::from((i + 1) * 4096 < data.len());
                let _ = write!(
                    seq,
                    "m={more};{}\x1b\\",
                    std::str::from_utf8(chunk).unwrap()
                );
            }
        }
        seq.push_str("\x1b8");
        write_terminal(out, &seq)
    }
}

#[test]
fn continuous_bars_share_a_baseline_and_border_color() {
    let mut wave = Wave {
        row: 4,
        column: 15,
        levels: vec![0, 128, 255],
        cell: (9, 20),
        sixel: false,
        rgb: [43, 87, 123],
    };
    assert_eq!(text(&[0, 36, 109, 182, 255, 146, 73, 36, 0]), "▁▂▄▆█▅▃▂▁");
    let (w, h, rgba) = wave.pixels();
    assert_eq!((w, h), (27, 20));
    for pixel in rgba[(h - 1) * w * 4..].chunks_exact(4) {
        assert_eq!(pixel, [43, 87, 123, 255]);
    }
    assert_eq!(rgba[3], 0);
    assert_eq!(rgba[18 * 4 + 3], 255);
    assert!(rgba[(17 * w) * 4 + 3] > 0 && rgba[(17 * w) * 4 + 3] < 255);
    let mut out = Vec::new();
    wave.paint(&mut out).unwrap();
    wave.clear(&mut out).unwrap();
    let kitty = String::from_utf8(out).unwrap();
    assert!(kitty.contains("a=T,f=100") && kitty.contains("a=d,d=I"));
    wave.sixel = true;
    let mut out = Vec::new();
    wave.paint(&mut out).unwrap();
    assert!(out.windows(2).any(|s| s == b"\x1bP"));
}
