use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{self, Cursor, IsTerminal, Write};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const SIDE: usize = 128;
const BUBBLE_HEIGHT: usize = SIDE / 2;
const HEIGHT: u16 = 6;
const BUBBLE_ROWS: u16 = HEIGHT / 2;
const IMAGE_ID: u32 = 0x454952;

macro_rules! portrait {
    ($name:literal) => {
        include_bytes!(concat!("../assets/companion/", $name, ".png"))
    };
}

const IDLE: usize = 0;
const BLINK: usize = 1;
const QUESTION: usize = 2;
const WORK: usize = 3;
const SLEEP: usize = 4;
const ANGRY: usize = 5;
const FURIOUS: usize = 6;
const ASSETS: &[&[u8]] = &[
    portrait!("idle"),
    portrait!("idle-blink"),
    portrait!("q"),
    portrait!("work"),
    portrait!("sleepy"),
    portrait!("angry"),
    portrait!("furious"),
    portrait!("glint-1"),
    portrait!("glint-2"),
    portrait!("glint-3"),
    portrait!("hum-1"),
    portrait!("hum-2"),
    portrait!("hum-3"),
];
const MOMENTS: &[&[(usize, u64)]] = &[
    &[(7, 400), (8, 400), (9, 400)],
    &[
        (10, 800),
        (11, 800),
        (12, 800),
        (IDLE, 400),
        (10, 800),
        (11, 800),
        (12, 800),
    ],
    &[(BLINK, 400), (IDLE, 400), (BLINK, 400)],
    &[(BLINK, 2000)],
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Kitty,
    Sixel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub row: u16,
    column: u16,
    columns: u16,
    pose: usize,
    bubble_rows: u16,
}

impl Placement {
    pub fn can_overpaint(self, old: Self, sixel: bool) -> bool {
        self.same_bounds(old) && (!sixel || !old.rows().any(|row| old.exposes_row(Some(self), row)))
    }

    fn same_bounds(self, old: Self) -> bool {
        (Self {
            pose: old.pose,
            ..self
        }) == old
    }

    // Sixel paints transparent pixels by leaving the terminal untouched. Restore
    // only rows where the old silhouette extends outside the new one (e.g. notes).
    pub fn exposes_row(self, next: Option<Self>, row: u16) -> bool {
        if !self.rows().contains(&row) {
            return false;
        }
        let Some(next) = next.filter(|p| self.same_bounds(*p)) else {
            return true;
        };
        let Some(y) = row.checked_sub(self.row + self.bubble_rows) else {
            return false;
        };
        if self.pose == next.pose {
            return false;
        }
        let (Some(before), Some(after)) = (&FRAMES[self.pose], &FRAMES[next.pose]) else {
            return true;
        };
        // Include both edges for source pixels straddling a terminal cell.
        let top = usize::from(y) * SIDE / usize::from(HEIGHT);
        let bottom = ((usize::from(y) + 1) * SIDE).div_ceil(usize::from(HEIGHT));
        let bytes = top * SIDE * 4..bottom * SIDE * 4;
        before[bytes.clone()]
            .chunks_exact(4)
            .zip(after[bytes].chunks_exact(4))
            .any(|(a, b)| a[3] >= 128 && b[3] < 128)
    }

    pub fn with_update(mut self) -> Self {
        if self.row >= BUBBLE_ROWS && BUBBLE.is_some() {
            self.bubble_rows = BUBBLE_ROWS;
            self.row -= BUBBLE_ROWS;
        }
        self
    }

    pub fn has_update(self) -> bool {
        self.bubble_rows != 0
    }

    pub fn rows(self) -> std::ops::Range<u16> {
        self.row..self.row + self.bubble_rows + HEIGHT
    }

    pub fn column(self) -> u16 {
        self.column
    }
}

pub struct Companion {
    protocol: Option<Protocol>,
    cell: (u16, u16),
    snow: Option<SnowDisplay>,
    pub foreground: Option<crossterm::style::Color>,
    pub enabled: bool,
    pub asked: bool,
    last_interaction: Instant,
    last_poke: Option<Instant>,
    poke_count: u8,
    next_moment: Instant,
    next_frame: Option<Instant>,
    moment: Option<(usize, Instant)>,
    started: Instant,
    uploaded: Option<((usize, bool), u32)>,
    refresh_image: bool,
    encoded: HashMap<(usize, bool, u16), String>,
}

impl Companion {
    pub fn new(output: &mut impl Write, accessible: bool, enabled: bool) -> io::Result<Self> {
        let (protocol, cell, snow, foreground) = probe(output, accessible)?;
        let now = Instant::now();
        Ok(Self {
            protocol,
            cell,
            snow,
            foreground,
            enabled,
            asked: false,
            last_interaction: now,
            last_poke: None,
            poke_count: 0,
            next_moment: now + moment_gap(),
            next_frame: None,
            moment: None,
            started: now,
            uploaded: None,
            refresh_image: false,
            encoded: HashMap::new(),
        })
    }

    #[cfg(unix)]
    pub fn refresh_kitty(&mut self, output: &mut impl Write, accessible: bool) -> io::Result<()> {
        let (protocol, cell, snow, foreground) = probe(output, accessible)?;
        self.protocol = protocol;
        self.cell = cell;
        self.snow = snow;
        self.foreground = foreground;
        self.refresh_image = true;
        self.uploaded = None;
        self.encoded.clear();
        Ok(())
    }

    pub fn resized(&mut self) {
        // A terminal can discard graphics on resize without changing the pose.
        self.refresh_image = true;
        self.encoded.clear();
        if let Some(cell) = measured_cell().filter(|cell| *cell != self.cell) {
            self.cell = cell;
        }
    }

    pub fn needs_repaint(&self) -> bool {
        self.refresh_image
    }

    pub fn next_frame(&self) -> Option<Instant> {
        self.next_frame
    }

    pub fn supported(&self) -> bool {
        self.protocol.is_some()
    }

    pub fn snow_display(&self) -> Option<SnowDisplay> {
        let display = self.snow?;
        Some(SnowDisplay {
            cell: measured_cell().unwrap_or(display.cell),
            ..display
        })
    }

    pub fn is_sixel(&self) -> bool {
        self.protocol == Some(Protocol::Sixel)
    }

    pub fn image_preview_cell(&self) -> Option<(u16, u16)> {
        self.protocol.map(|_| self.cell)
    }

    pub fn wake(&mut self) {
        if self.enabled && self.supported() {
            let now = Instant::now();
            self.last_interaction = now;
            self.moment = None;
            self.next_moment = now + moment_gap();
        }
    }

    pub fn placement(
        &mut self,
        width: u16,
        height: u16,
        border: Option<u16>,
        accessible: bool,
        reduced: bool,
        working: bool,
    ) -> Option<Placement> {
        self.next_frame = None;
        self.protocol?;
        let border = border?;
        if !self.enabled || accessible || width < 48 || height < 20 {
            return None;
        }
        let now = Instant::now();
        if working && !self.asked {
            self.last_interaction = now;
        }
        let reaction = if self.poke_count >= 3 { FURIOUS } else { ANGRY };
        let reaction_duration = if reaction == FURIOUS { 1300 } else { 1000 };
        let pose = if self
            .last_poke
            .is_some_and(|last| now - last < Duration::from_millis(reaction_duration))
        {
            self.next_frame = self
                .last_poke
                .map(|t| t + Duration::from_millis(reaction_duration));
            reaction
        } else if self.asked {
            if now - self.last_interaction >= Duration::from_secs(60) {
                SLEEP
            } else {
                QUESTION
            }
        } else if working {
            WORK
        } else if now - self.last_interaction >= Duration::from_secs(60) {
            SLEEP
        } else {
            IDLE
        };

        let pose = if pose != IDLE || reduced {
            if self.moment.take().is_some() || now >= self.next_moment {
                self.next_moment = now + moment_gap();
            }
            pose
        } else {
            self.idle_pose(now)
        };
        let (cell_width, cell_height) = self.cell;
        let columns = (f64::from(HEIGHT * cell_height) / f64::from(cell_width))
            .round_ties_even()
            .clamp(1.0, f64::from(width - 1)) as u16;
        Some(Placement {
            row: border.saturating_sub(HEIGHT),
            column: width - columns - 1,
            bubble_rows: 0,
            columns,
            pose,
        })
    }

    fn idle_pose(&mut self, now: Instant) -> usize {
        if self.moment.is_none() && now >= self.next_moment {
            self.moment = Some((random() as usize % MOMENTS.len(), now));
        }
        if let Some((index, start)) = self.moment {
            let mut end = start;
            for &(pose, duration) in MOMENTS[index] {
                end += Duration::from_millis(duration);
                if now < end {
                    self.next_frame = Some(end);
                    return pose;
                }
            }
            self.moment = None;
            self.next_moment = now + moment_gap();
        }
        let elapsed = (now - self.started).as_millis() as u64;
        let phase = elapsed % 4000;
        let (pose, boundary) = match phase {
            0..3200 => (IDLE, 3200),
            3200..3600 => (BLINK, 3600),
            _ => (IDLE, 7200),
        };
        let deadline = self.started + Duration::from_millis(elapsed - phase + boundary);
        self.next_frame = Some(deadline.min(self.next_moment));
        pose
    }

    pub fn poke(&mut self, placement: Option<Placement>, x: u16, y: u16) -> bool {
        let Some(place) = placement else { return false };
        let left = place.column;
        let top = place.row + place.bubble_rows;
        if !(left..left + place.columns).contains(&x) || !(top..top + HEIGHT).contains(&y) {
            return false;
        }
        let x = usize::from(x - left) * SIDE;
        let y = usize::from(y - top) * SIDE;
        let columns = usize::from(place.columns);
        let rows = usize::from(HEIGHT);
        let Some(pixels) = FRAMES[place.pose].as_ref() else {
            return false;
        };
        if !(y / rows..((y + SIDE) / rows).max(y / rows + 1)).any(|y| {
            (x / columns..((x + SIDE) / columns).max(x / columns + 1))
                .any(|x| pixels[(y * SIDE + x) * 4 + 3] >= 128)
        }) {
            return false;
        }
        let now = Instant::now();
        self.poke_count = if self
            .last_poke
            .is_some_and(|last| now - last <= Duration::from_secs(3))
        {
            self.poke_count.saturating_add(1)
        } else {
            1
        };
        self.last_poke = Some(now);
        self.wake();
        true
    }

    pub fn clear(&mut self, output: &mut impl Write) -> io::Result<()> {
        if let Some((_, id)) = self.uploaded.take() {
            write_terminal(output, &format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"))?;
        }
        Ok(())
    }

    pub fn paint(&mut self, place: Placement, output: &mut impl Write) -> io::Result<()> {
        let Some(pixels) = FRAMES[place.pose].as_ref() else {
            return Ok(());
        };
        let key = (place.pose, place.has_update());
        let columns = place.columns;
        let rows = HEIGHT + place.bubble_rows;
        let height = if place.has_update() {
            SIDE + BUBBLE_HEIGHT
        } else {
            SIDE
        };
        let kitty = self.protocol == Some(Protocol::Kitty);
        let entry = self
            .encoded
            .entry((place.pose, place.has_update(), columns));
        let data = match entry {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let combined;
                let pixels = if place.has_update() {
                    combined = with_bubble(pixels);
                    &combined
                } else {
                    pixels
                };
                entry.insert(if kitty {
                    kitty_frame(place.pose, pixels, height)?
                } else {
                    encode_sixel(
                        pixels,
                        SIDE,
                        height,
                        usize::from(columns) * usize::from(self.cell.0),
                        usize::from(rows) * usize::from(self.cell.1),
                    )
                })
            }
        };
        let mut sequence = String::new();
        let mut old_image = None;
        let mut image_id = IMAGE_ID;
        if self.protocol == Some(Protocol::Kitty) {
            match self.uploaded {
                Some((pose, id)) if pose == key && !self.refresh_image => {
                    image_id = id;
                }
                previous => {
                    old_image = previous.map(|(_, id)| id);
                    // Place the next sprite before releasing the visible one.
                    image_id += u32::from(old_image == Some(IMAGE_ID));
                    for (offset, chunk) in data.as_bytes().chunks(4096).enumerate() {
                        let more = usize::from((offset + 1) * 4096 < data.len());
                        let _ = write!(
                            sequence,
                            "\x1b_Ga=t,f=100,i={image_id},q=2,m={more};{}\x1b\\",
                            std::str::from_utf8(chunk).expect("base64 ASCII")
                        );
                    }
                }
            }
        }
        let _ = write!(
            sequence,
            "\x1b7\x1b[{};{}H",
            place.row + 1,
            place.column + 1
        );
        if self.protocol == Some(Protocol::Kitty) {
            let _ = write!(
                sequence,
                "\x1b_Ga=p,i={image_id},p=1,c={columns},r={rows},z=1,C=1,q=2\x1b\\"
            );
        } else {
            sequence.push_str(data);
        }
        sequence.push_str("\x1b8");
        if let Some(id) = old_image {
            let _ = write!(sequence, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
        }
        write_terminal(output, &sequence)?;
        self.refresh_image = false;
        if self.protocol == Some(Protocol::Kitty) {
            self.uploaded = Some((key, image_id));
        }
        Ok(())
    }
}

impl Drop for Companion {
    fn drop(&mut self) {
        let _ = self.clear(&mut io::stdout().lock());
    }
}

fn random() -> u64 {
    uuid::Uuid::new_v4().as_u128() as u64
}

fn moment_gap() -> Duration {
    Duration::from_millis(8000 + random() % 14001)
}

pub(crate) fn write_terminal(output: &mut impl Write, sequence: &str) -> io::Result<()> {
    if std::env::var_os("TMUX").is_some_and(|value| !value.is_empty()) {
        write!(
            output,
            "\x1bPtmux;{}\x1b\\",
            sequence.replace('\x1b', "\x1b\x1b")
        )?;
    } else {
        output.write_all(sequence.as_bytes())?;
    }
    output.flush()
}

fn measured_cell() -> Option<(u16, u16)> {
    let size = crossterm::terminal::window_size().ok()?;
    let width = size.width.checked_div(size.columns)?;
    let height = size.height.checked_div(size.rows)?;
    valid_cell(width, height).then_some((width, height))
}

fn valid_cell(width: u16, height: u16) -> bool {
    (1..=128).contains(&width) && (1..=128).contains(&height)
}

#[derive(Clone, Copy)]
pub struct SnowDisplay {
    pub sixel: bool,
    pub cell: (u16, u16),
    pub background: Option<crossterm::style::Color>,
}

type GraphicsProbe = (
    Option<Protocol>,
    (u16, u16),
    Option<SnowDisplay>,
    Option<crossterm::style::Color>,
);

#[cfg(windows)]
fn read_console_reply(reply: &mut Vec<u8>, deadline: Instant) -> bool {
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::{
            Console::{GetStdHandle, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, STD_INPUT_HANDLE},
            Threading::WaitForSingleObject,
        },
    };

    // Terminal replies are characters, not physical keystrokes. In particular
    // ESC can arrive without VK_ESCAPE and be dropped by key translation.
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u32;
    if unsafe { WaitForSingleObject(input, timeout) } != WAIT_OBJECT_0 {
        return false;
    }
    let mut records = [INPUT_RECORD::default(); 128];
    let mut count = 0;
    // The startup probe is the only reader until the event loop starts.
    if unsafe {
        ReadConsoleInputW(
            input,
            records.as_mut_ptr(),
            records.len() as u32,
            &mut count,
        )
    } == 0
    {
        return false;
    }
    for record in &records[..count as usize] {
        if u32::from(record.EventType) == KEY_EVENT {
            // EventType identifies the active union member. The W API supplies UTF-16.
            let key = unsafe { record.Event.KeyEvent };
            let ch = unsafe { key.uChar.UnicodeChar };
            if key.bKeyDown != 0 && (1..=127).contains(&ch) {
                let repeats = usize::from(key.wRepeatCount.max(1)).min(4096 - reply.len());
                reply.extend(std::iter::repeat_n(ch as u8, repeats));
            }
        }
    }
    true
}

static DA: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\x1b\[\?([0-9;]*)c").unwrap());
static CELL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\x1b\[6;(\d+);(\d+)t").unwrap());

fn probe(output: &mut impl Write, accessible: bool) -> io::Result<GraphicsProbe> {
    if accessible
        || std::env::var_os("NO_COLOR").is_some()
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
    {
        return Ok((None, (10, 20), None, None));
    }
    let measured = measured_cell();
    write_terminal(output, "\x1b_Gi=4549,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\")?;
    if measured.is_none() {
        output.write_all(b"\x1b[16t")?;
    }
    let direct = std::env::var_os("TMUX").is_none() && std::env::var_os("STY").is_none();
    if direct {
        output.write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\")?;
    }
    output.write_all(b"\x1b[c")?;
    output.flush()?;

    let deadline = Instant::now() + Duration::from_millis(250);
    let mut reply = Vec::new();

    while Instant::now() < deadline && reply.len() < 4096 {
        #[cfg(windows)]
        if !read_console_reply(&mut reply, deadline) {
            break;
        }
        #[cfg(unix)]
        {
            let mut fd = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as i32;
            // The descriptor refers to the terminal already placed in raw mode by Screen.
            if unsafe { libc::poll(&mut fd, 1, timeout) } <= 0 || fd.revents & libc::POLLIN == 0 {
                break;
            }
            let mut bytes = [0; 512];
            // Use the descriptor directly so no input remains in a buffered stdin reader.
            let count = unsafe { libc::read(fd.fd, bytes.as_mut_ptr().cast(), bytes.len()) };
            if count < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            let count = count as usize;
            if count == 0 {
                break;
            }
            reply.extend_from_slice(&bytes[..count]);
        }
        let response = String::from_utf8_lossy(&reply);
        // ConPTY can return device attributes before the cell-size response.
        if DA.is_match(&response)
            && (!cfg!(windows) || measured.is_some() || CELL.is_match(&response))
        {
            break;
        }
    }
    Ok(graphics_reply(
        &String::from_utf8_lossy(&reply),
        measured,
        direct,
    ))
}

fn graphics_reply(reply: &str, measured: Option<(u16, u16)>, direct: bool) -> GraphicsProbe {
    let kitty = reply.contains("\x1b_Gi=4549;OK\x1b\\");
    let protocol = if DA
        .captures_iter(reply)
        .any(|da| da[1].split(';').any(|code| code == "4"))
    {
        Some(Protocol::Sixel)
    } else if kitty {
        Some(Protocol::Kitty)
    } else {
        None
    };
    let reported = CELL
        .captures(reply)
        .and_then(|size| Some((size[2].parse().ok()?, size[1].parse().ok()?)));
    let env_cell = || {
        Some((
            std::env::var("TEXTUAL_CELL_WIDTH").ok()?.parse().ok()?,
            std::env::var("TEXTUAL_CELL_HEIGHT").ok()?.parse().ok()?,
        ))
    };
    let actual_cell = measured
        .or(reported.filter(|&(w, h)| valid_cell(w, h)))
        .or_else(|| env_cell().filter(|&(w, h)| valid_cell(w, h)));
    // Direct placements can outlive a pane when an intermediary passes the escapes through.
    let snow_display = if protocol.is_some() && direct {
        actual_cell.map(|cell| SnowDisplay {
            sixel: !kitty,
            cell,
            background: default_color(reply, "11"),
        })
    } else {
        None
    };
    let cell = actual_cell.unwrap_or((10, 20));
    (protocol, cell, snow_display, default_color(reply, "10"))
}

#[test]
fn windows_terminal_graphics_reply() {
    let (protocol, cell, snow, _) = graphics_reply("\x1b[6;21;10t\x1b[?61;4;6;22c", None, true);
    assert!(matches!(protocol, Some(Protocol::Sixel)));
    assert_eq!(cell, (10, 21));
    let display = snow.unwrap();
    assert!(display.sixel);
    assert_eq!(display.cell, cell);
    let (_, _, delayed, _) = graphics_reply("\x1b[?61;4;6c\x1b[6;18;9t", None, true);
    assert_eq!(delayed.unwrap().cell, (9, 18));
    let (protocol, _, snow, _) = graphics_reply("\x1b[6;21;10t\x1b[?61;24c", None, true);
    assert!(protocol.is_none() && snow.is_none());
}

fn default_color(reply: &str, code: &str) -> Option<crossterm::style::Color> {
    let (_, value) = reply.split_once(&format!("\x1b]{code};rgb:"))?;
    let value = value.split(['\x1b', '\x07']).next()?;
    let mut parts = value.split('/');
    let mut component = || {
        let digits = parts.next()?;
        if !(1..=4).contains(&digits.len()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        let max = (1 << (4 * digits.len())) - 1;
        Some((value * 255 / max) as u8)
    };
    Some(crossterm::style::Color::Rgb {
        r: component()?,
        g: component()?,
        b: component()?,
    })
}

static FRAMES: LazyLock<Vec<Option<Vec<u8>>>> = LazyLock::new(|| {
    ASSETS
        .iter()
        .map(|asset| decode_frame(asset).ok())
        .collect()
});

fn decode_frame(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().map_err(io::Error::other)?;
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| io::Error::other("portrait too large"))?
    ];
    let frame = reader.next_frame(&mut pixels).map_err(io::Error::other)?;
    pixels.truncate(frame.buffer_size());
    if frame.color_type != png::ColorType::Rgba {
        return Err(io::Error::other("portrait needs RGBA pixels"));
    }
    if (frame.width, frame.height) == (128, 128) {
        return Ok(pixels);
    }

    let offset = reader
        .info()
        .uncompressed_latin1_text
        .iter()
        .find(|chunk| chunk.keyword == "offset")
        .and_then(|chunk| chunk.text.split_once(','))
        .and_then(|(x, y)| Some((x.parse::<usize>().ok()?, y.parse::<usize>().ok()?)))
        .ok_or_else(|| io::Error::other("portrait delta needs an offset"))?;
    let (width, height) = (frame.width as usize, frame.height as usize);
    if offset.0 + width > SIDE || offset.1 + height > SIDE {
        return Err(io::Error::other("portrait delta outside canvas"));
    }
    let mut canvas = decode_frame(ASSETS[IDLE])?;
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if pixel[3] > 0 {
            let start = ((offset.1 + index / width) * SIDE + offset.0 + index % width) * 4;
            canvas[start..start + 4].copy_from_slice(pixel);
        }
    }
    Ok(canvas)
}

static BUBBLE: LazyLock<Option<Vec<u8>>> = LazyLock::new(|| {
    let image = image::load_from_memory(portrait!("update"))
        .ok()?
        .into_rgba8();
    (image.dimensions() == (SIDE as u32, BUBBLE_HEIGHT as u32)).then(|| image.into_raw())
});

fn with_bubble(sprite: &[u8]) -> Vec<u8> {
    let bubble = BUBBLE.as_ref().expect("checked during placement");
    [bubble.as_slice(), sprite].concat()
}

fn kitty_frame(pose: usize, pixels: &[u8], height: usize) -> io::Result<String> {
    if height == SIDE && matches!(pose, IDLE | WORK | SLEEP | ANGRY | FURIOUS) {
        return Ok(STANDARD.encode(ASSETS[pose]));
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, SIDE as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .map_err(io::Error::other)?
        .write_image_data(pixels)
        .map_err(io::Error::other)?;
    Ok(STANDARD.encode(png))
}

pub(crate) fn encode_sixel(
    pixels: &[u8],
    source_width: usize,
    source_height: usize,
    width: usize,
    height: usize,
) -> String {
    let mut palette = HashMap::new();
    let mut definitions = String::new();
    let mut bands = String::new();
    for top in (0..height).step_by(6) {
        let mut band = BTreeMap::<usize, Vec<u8>>::new();
        for row in top..height.min(top + 6) {
            for x in 0..width {
                let source_x = (2 * x + 1) * source_width / (2 * width);
                let source_y = (2 * row + 1) * source_height / (2 * height);
                let start = (source_y * source_width + source_x) * 4;
                let [r, g, b, alpha] = pixels[start..start + 4].try_into().expect("RGBA pixel");
                if alpha < 128 {
                    continue;
                }
                let index = palette.len();
                let color = *palette.entry([r, g, b]).or_insert_with(|| {
                    let [r, g, b] = [r, g, b].map(|v| (u16::from(v) * 100 + 127) / 255);
                    let _ = write!(definitions, "#{index};2;{r};{g};{b}");
                    index
                });
                band.entry(color).or_insert_with(|| vec![0; width])[x] |= 1 << (row - top);
            }
        }
        for (color, bits) in band {
            let _ = write!(bands, "#{color}");
            let length = bits
                .iter()
                .rposition(|&bits| bits != 0)
                .map_or(0, |last| last + 1);
            let mut rest = &bits[..length];
            while let Some(&value) = rest.first() {
                let count = rest.iter().take_while(|&&next| next == value).count();
                let ch = char::from(63 + value);
                if count >= 4 {
                    let _ = write!(bands, "!{count}{ch}");
                } else {
                    bands.extend(std::iter::repeat_n(ch, count));
                }
                rest = &rest[count..];
            }
            bands.push('$');
        }
        if top + 6 < height {
            bands.push('-');
        }
    }
    format!("\x1bP0;1;0q\"1;1;{width};{height}{definitions}{bands}\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn place(pose: usize) -> Placement {
        Placement {
            row: 3,
            column: 50,
            columns: 12,
            pose,
            bubble_rows: 0,
        }
    }

    #[test]
    fn companion_animation_deadlines() {
        let mut sprite = Companion::new(&mut Vec::new(), true, true).unwrap();
        let start = sprite.started;
        assert_eq!(sprite.idle_pose(start), IDLE);
        let blink = start + Duration::from_millis(3200);
        assert_eq!(sprite.next_frame(), Some(blink));
        assert_eq!(sprite.idle_pose(blink), BLINK);
        assert_eq!(
            sprite.next_frame(),
            Some(blink + Duration::from_millis(400))
        );
        sprite.moment = Some((0, blink));
        assert_eq!(sprite.idle_pose(blink + Duration::from_millis(450)), 8);
        assert_eq!(
            sprite.next_frame(),
            Some(blink + Duration::from_millis(800))
        );
    }

    #[test]
    fn companion_sixel_idle_animations_do_not_erase_rows() {
        let idle = place(IDLE);
        for pose in [BLINK, 7, 8, 9] {
            assert!(place(pose).can_overpaint(idle, true), "enter {pose}");
            assert!(idle.can_overpaint(place(pose), true), "leave {pose}");
        }
        for pose in [10, 11, 12] {
            let humming = place(pose);
            let restored = humming
                .rows()
                .filter(|&row| humming.exposes_row(Some(idle), row))
                .count();
            assert!(restored < usize::from(HEIGHT));
        }
        assert!(!idle.can_overpaint(idle.with_update(), true));
        let mut sprite = Companion::new(&mut Vec::new(), true, true).unwrap();
        sprite.protocol = Some(Protocol::Sixel);
        for pose in [IDLE, BLINK, IDLE] {
            sprite.paint(place(pose), &mut Vec::new()).unwrap();
        }
        assert_eq!(sprite.encoded.len(), 2);
    }

    #[test]
    fn companion_kitty_replaces_before_deleting() {
        let mut sprite = Companion::new(&mut Vec::new(), true, true).unwrap();
        sprite.protocol = Some(Protocol::Kitty);
        sprite.paint(place(IDLE), &mut Vec::new()).unwrap();
        let mut packet = Vec::new();
        sprite.paint(place(BLINK), &mut packet).unwrap();
        sprite.clear(&mut Vec::new()).unwrap();
        let data = String::from_utf8(packet).unwrap();
        assert!(data.find("_Ga=p").unwrap() < data.find("_Ga=d").unwrap());
    }
}
