use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use base64::{Engine as _, engine::general_purpose::STANDARD};

use crate::tui_companion::{encode_sixel, write_terminal};

const IMAGE_ID: u32 = 0x454a00;
pub(crate) const ROWS: u16 = 4;
const COLUMNS: u16 = 16;

#[derive(Default)]
pub(crate) struct DraftImages {
    images: HashMap<String, ImageState>,
    uploaded: usize,
}

enum ImageState {
    Loading(Receiver<Option<Thumbnail>>),
    Ready(Option<Rc<Thumbnail>>),
}

#[derive(PartialEq)]
struct Thumbnail {
    width: usize,
    height: usize,
    sixel_pixels: Vec<u8>,
    png: String,
}

impl Thumbnail {
    fn load(id: &str) -> Option<Self> {
        let path = crate::attachments::path(id).ok()?;
        let mut reader = image::ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        let image = reader.decode().ok()?.thumbnail(160, 96).into_rgba8();
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 {
            return None;
        }
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.write_header().ok()?.write_image_data(&image).ok()?;
        let mut sixel_pixels = image.into_raw();
        for pixel in sixel_pixels.as_chunks_mut::<4>().0 {
            for color in &mut pixel[..3] {
                *color = ((u16::from(*color) + 25) / 51 * 51) as u8;
            }
        }
        Some(Self {
            width: width as usize,
            height: height as usize,
            sixel_pixels,
            png: STANDARD.encode(png),
        })
    }
}

#[derive(PartialEq)]
pub(crate) struct ImagePlacement {
    pub row: u16,
    column: u16,
    columns: u16,
    rows: u16,
    pixels: (usize, usize),
    thumbnail: Rc<Thumbnail>,
}

impl ImagePlacement {
    pub fn rows(&self) -> std::ops::Range<u16> {
        self.row..self.row + self.rows
    }
}

impl DraftImages {
    pub fn sync(&mut self, ids: &[String]) -> bool {
        let previous = self.images.len();
        self.images.retain(|id, _| ids.contains(id));
        let mut changed = self.images.len() != previous;
        for id in ids {
            let state = self.images.entry(id.clone()).or_insert_with(|| {
                let (send, receive) = mpsc::channel();
                let id = id.clone();
                std::thread::spawn(move || {
                    let _ = send.send(Thumbnail::load(&id));
                });
                ImageState::Loading(receive)
            });
            if let ImageState::Loading(receive) = state {
                match receive.try_recv() {
                    Ok(image) => {
                        *state = ImageState::Ready(image.map(Rc::new));
                        changed = true;
                    }
                    Err(TryRecvError::Disconnected) => *state = ImageState::Ready(None),
                    Err(TryRecvError::Empty) => {}
                }
            }
        }
        changed
    }

    pub fn layout(&self, ids: &[String], width: u16, cell: (u16, u16)) -> Vec<ImagePlacement> {
        let (cell_width, cell_height) = (usize::from(cell.0), usize::from(cell.1));
        let mut column = 3;
        let mut placements = Vec::new();
        for id in ids {
            let Some(ImageState::Ready(Some(thumbnail))) = self.images.get(id) else {
                continue;
            };
            let available = width.saturating_sub(column + 1);
            if available < 3 {
                break;
            }
            let max_width = usize::from(available.min(COLUMNS)) * cell_width;
            let max_height = usize::from(ROWS) * cell_height;
            let scale = (max_width as f64 / thumbnail.width as f64)
                .min(max_height as f64 / thumbnail.height as f64);
            let pixels = (
                ((thumbnail.width as f64 * scale).floor() as usize).max(1),
                ((thumbnail.height as f64 * scale).floor() as usize).max(1),
            );
            let columns = pixels.0.div_ceil(cell_width) as u16;
            let rows = pixels.1.div_ceil(cell_height) as u16;
            placements.push(ImagePlacement {
                row: 0,
                column,
                columns,
                rows,
                pixels,
                thumbnail: Rc::clone(thumbnail),
            });
            column += columns + 2;
        }
        placements
    }

    pub fn clear(&mut self, output: &mut impl Write) -> io::Result<()> {
        if self.uploaded == 0 {
            return Ok(());
        }
        let mut sequence = String::new();
        for index in 0..self.uploaded {
            let id = IMAGE_ID + index as u32;
            let _ = write!(sequence, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
        }
        write_terminal(output, &sequence)?;
        self.uploaded = 0;
        Ok(())
    }

    pub fn paint(
        &mut self,
        previews: &[ImagePlacement],
        sixel: bool,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let mut sequence = String::new();
        for (index, preview) in previews.iter().enumerate() {
            let thumbnail = &preview.thumbnail;
            let _ = write!(
                sequence,
                "\x1b7\x1b[{};{}H",
                preview.row + 1,
                preview.column + 1
            );
            if sixel {
                sequence.push_str(&encode_sixel(
                    &thumbnail.sixel_pixels,
                    thumbnail.width,
                    thumbnail.height,
                    preview.pixels.0,
                    preview.pixels.1,
                ));
            } else {
                let id = IMAGE_ID + index as u32;
                let data = &thumbnail.png;
                for (offset, chunk) in data.as_bytes().chunks(4096).enumerate() {
                    let more = usize::from((offset + 1) * 4096 < data.len());
                    sequence.push_str("\x1b_G");
                    if offset == 0 {
                        let _ = write!(sequence, "a=t,f=100,i={id},q=2,");
                    }
                    let _ = write!(
                        sequence,
                        "m={more};{}\x1b\\",
                        std::str::from_utf8(chunk).expect("base64 ASCII")
                    );
                }
                let _ = write!(
                    sequence,
                    "\x1b_Ga=p,i={id},p=1,c={},r={},z=1,C=1,q=2\x1b\\",
                    preview.columns, preview.rows
                );
            }
            sequence.push_str("\x1b8");
        }
        if !sixel {
            self.uploaded = previews.len();
        }
        write_terminal(output, &sequence)
    }
}
