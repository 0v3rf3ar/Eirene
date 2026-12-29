//! Offline push-to-talk. Prepare the device off the UI thread and start on key-down.
//! Only a completed take enters the editable composer.
use crate::composer::Composer;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const RATE: usize = 16000;
// Allow for the keyboard's initial repeat delay, then require a rapid pair.
const HOLD: Duration = Duration::from_millis(150);
const FIRST_REPEAT: Duration = Duration::from_millis(1100);
const REPEAT_GAP: Duration = Duration::from_millis(200);

unsafe extern "C" {
    fn voice_open() -> *mut c_void;
    fn voice_begin(mic: *mut c_void) -> bool;
    fn voice_pause(mic: *mut c_void);
    fn voice_samples(mic: *mut c_void, samples: *mut *const f32) -> usize;
    fn voice_stop(mic: *mut c_void);

}

struct Microphone(*mut c_void);

impl Microphone {
    fn open() -> Result<Self, String> {
        // The native capture owns its device and callback buffer until voice_stop.
        let ptr = unsafe { voice_open() };
        if ptr.is_null() {
            return Err(
                "Cannot open the default microphone. Check input settings and permissions.".into(),
            );
        }
        Ok(Self(ptr))
    }

    fn samples(&self) -> &[f32] {
        let mut data = std::ptr::null();
        // Only the published, immutable prefix is borrowed, at most until drop.
        unsafe {
            let count = voice_samples(self.0, &mut data);
            std::slice::from_raw_parts(data, count)
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        unsafe { voice_stop(self.0) };
    }
}

// Compare 20 ms frames against nearby quiet frames so the gate follows mic
// gain and fan speed. Require 100 ms of activity to reject short noise bursts.
fn speech_region(audio: &[f32]) -> Option<std::ops::Range<usize>> {
    const FRAME: usize = RATE / 50;
    const WINDOW: usize = 50;
    if audio.len() < RATE / 5 {
        return None;
    }
    let power: Vec<_> = audio
        .chunks_exact(FRAME)
        .map(|frame| frame.iter().map(|x| x * x).sum::<f32>() / FRAME as f32)
        .collect();
    let mut first = None;
    let mut last = 0;
    for start in (0..power.len()).step_by(WINDOW / 2) {
        let end = (start + WINDOW).min(power.len());
        let frames = &power[end.saturating_sub(WINDOW)..end];
        let mut sorted = frames.to_vec();
        let floor = *sorted
            .select_nth_unstable_by(frames.len() / 5, f32::total_cmp)
            .1;
        // A 6 dB rise above the local background, with a low absolute floor.
        let threshold = (4.0 * floor).max(0.0004_f32.powi(2));
        for (i, run) in frames.windows(5).enumerate() {
            if run.iter().filter(|&&p| p > threshold).count() >= 4
                && run[0] > threshold
                && run[4] > threshold
            {
                let index = end - frames.len() + i;
                first.get_or_insert(index);
                last = last.max(index + 5);
            }
        }
        if end == power.len() {
            break;
        }
    }
    // Leave room for soft consonants at either end.
    Some(first?.saturating_sub(15) * FRAME..audio.len().min((last + 15) * FRAME))
}

// Preserve consonants on both sides of a long pause. Only compact frames
// below the absolute gate floor, never sustained low-volume speech above it.
fn shorten_pauses(audio: &[f32]) -> Vec<f32> {
    const FRAME: usize = RATE / 50;
    let mut out = Vec::with_capacity(audio.len());
    let mut start = 0;
    let mut quiet = 0;
    for (i, frame) in audio.chunks_exact(FRAME).enumerate() {
        if frame.iter().all(|x| x.abs() < 0.001) {
            quiet += 1;
        } else {
            if quiet >= 75 {
                out.extend_from_slice(&audio[start..(i - quiet + 15) * FRAME]);
                start = (i - 15) * FRAME;
            }
            quiet = 0;
        }
    }
    out.extend_from_slice(&audio[start..]);
    out
}

struct Engine(tinyasr::Models);

impl Engine {
    fn load() -> Result<Self, String> {
        fn unpack(bytes: &[u8]) -> Result<Vec<u8>, String> {
            use std::io::Read;
            let mut data = Vec::new();
            flate2::read::GzDecoder::new(bytes)
                .read_to_end(&mut data)
                .map_err(|e| e.to_string())?;
            Ok(data)
        }
        let mut models = tinyasr::Models::load(tinyasr::Files {
            asr: &unpack(include_bytes!("../assets/voice/en-es-it-pt.tzf.gz"))?,
            vad: &unpack(include_bytes!("../assets/voice/silero_vad.onnx.gz"))?,
        })?;
        models.set_threads(2);
        Ok(Self(models))
    }

    fn decode(&self, audio: &[f32], cancel: &AtomicBool, retry: bool) -> Result<String, String> {
        let beam = if retry { 1 } else { tinyasr::DEFAULT_BEAM };
        let mut job = tinyasr::Transcription::new(&self.0, "en", beam)?;
        job.push(audio);
        job.finish();
        let mut text = String::new();
        while !cancel.load(Ordering::Relaxed) {
            let Some(words) = job.next() else { break };
            for word in words {
                if !text.is_empty() && !word.join {
                    text.push(' ');
                }
                text.push_str(&word.text);
            }
        }
        Ok(crate::terminal_text(&text))
    }
}

#[derive(Default)]
struct Transcript {
    visible: String,
    #[cfg(not(windows))]
    draft: Vec<String>,
}

// Match whole words across changes in case and punctuation. Require more
// evidence for short phrases, which people often deliberately repeat.
fn repeated_phrase(words: &[String]) -> Option<(usize, usize)> {
    for width in 1..=16.min(words.len() / 4) {
        let phrase = &words[..width];
        let minimum = if width < 3 { 6 } else { 4 };
        let mut end = width;
        let mut copies = 1;
        while words[end..].starts_with(phrase) {
            copies += 1;
            end += width;
        }
        if copies >= minimum {
            return Some((width, end));
        }
    }
    None
}

fn normalized_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| {
            let core = word.trim_matches(|c: char| c.is_ascii_punctuation());
            if core.is_empty() { word } else { core }.to_ascii_lowercase()
        })
        .collect()
}

fn clean_dictation(text: &str) -> Vec<String> {
    let words: Vec<_> = text.split_whitespace().collect();
    let keys = normalized_words(text);
    let mut result: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        if let Some((width, length)) = repeated_phrase(&keys[i..]) {
            let mut end = i + length;
            // A loop can briefly vary its ending before repeating again.
            // Bridge only when another confirmed run of the same phrase follows.
            if width >= 3 {
                let phrase = &keys[i..i + width];
                while let Some(next) = (end + 1..=keys.len().min(end + 2)).find(|&j| {
                    keys[j..]
                        .strip_prefix(phrase)
                        .is_some_and(|tail| tail.starts_with(phrase))
                }) {
                    end = next;
                    while keys[end..].starts_with(phrase) {
                        end += width;
                    }
                }
            }
            let after_sentence = result.last().is_some_and(|s| s.ends_with(['.', '!', '?']));
            if after_sentence
                && !words[end..]
                    .iter()
                    .any(|w| w.contains(char::is_alphanumeric))
            {
                return result;
            }
            if words[i..i + width]
                .iter()
                .any(|w| w.contains(char::is_alphanumeric))
            {
                result.extend(words[i..i + width].iter().map(|w| w.to_string()));
            }
            i = end;
        } else {
            result.push(words[i].to_owned());
            i += 1;
        }
    }
    result
}

fn suspect(text: &str, samples: usize) -> bool {
    let seconds = samples.div_ceil(RATE);
    let words = normalized_words(text);
    words.len() > 6 * seconds + 4
        || text.len() > 80 * seconds + 64
        || (0..words.len()).any(|i| repeated_phrase(&words[i..]).is_some())
}

impl Transcript {
    fn update(&mut self, text: &str, final_pass: bool) {
        static NAME: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)\be?irene\b").unwrap());
        let text = NAME.replace_all(text, "Eirene");
        let words = clean_dictation(&text);
        // A final decode can lose speech after the gate or retry rejects it.
        // Keep the preview for this take only. reset() clears it between takes.
        if final_pass {
            if !words.is_empty() {
                self.visible = words.join(" ");
            }
            #[cfg(not(windows))]
            {
                // The stable preview hides the last two words on these terminals.
                if words.is_empty() && !self.visible.is_empty() {
                    let draft = self.draft.join(" ");
                    if draft.starts_with(&self.visible) {
                        self.visible = draft;
                    }
                }
                self.draft.clear();
            }
            return;
        }
        #[cfg(windows)]
        {
            // DecodeCache already rejects suspect previews. A short utterance may
            // produce just one result before release, even during a long pause.
            if !words.is_empty() {
                self.visible = words.join(" ");
            }
        }
        #[cfg(not(windows))]
        {
            // Never render a raw hypothesis. Keep the last stable preview through
            // temporary revisions, leaving two words for punctuation and word splits.
            let agreed = words
                .iter()
                .zip(&self.draft)
                .take(words.len().saturating_sub(2))
                .take_while(|(a, b)| a == b)
                .count();
            if agreed > self.visible.split_whitespace().count() {
                self.visible = words[..agreed].join(" ");
            }
            self.draft = words;
        }
    }
}

struct Job {
    cancel: Arc<AtomicBool>,
    take: u64,
    audio: Vec<f32>,
    final_pass: bool,
}

enum Update {
    Loaded,
    MicReady,
    Unchanged(u64),
    Text(u64, String, bool),
}

// Within one take the microphone buffer is append-only. Equal ranges
// identify identical speech even when more silence has been recorded.
#[derive(Default)]
struct DecodeCache {
    last: Option<(u64, std::ops::Range<usize>, String)>,
}

impl DecodeCache {
    fn run(
        &mut self,
        job: &Job,
        mut decode: impl FnMut(&[f32], bool) -> Result<String, String>,
    ) -> Result<Update, String> {
        let range = speech_region(&job.audio).unwrap_or_default();
        if let Some((id, previous, _)) = &self.last
            && *id == job.take
            && *previous == range
        {
            return Ok(if job.final_pass {
                Update::Text(job.take, self.last.take().unwrap().2, true)
            } else {
                // A cache hit is not a second independent confirmation.
                Update::Unchanged(job.take)
            });
        }
        self.last = None;
        let audio = shorten_pauses(&job.audio[range.clone()]);
        if audio.is_empty() {
            return Ok(Update::Text(job.take, String::new(), job.final_pass));
        }
        let peak = audio.iter().fold(0.0_f32, |p, x| p.max(x.abs()));
        let mut audio = audio;
        if peak > 0. && peak < 0.2 {
            let gain = (0.2 / peak).min(20.);
            for sample in &mut audio {
                *sample *= gain;
            }
        }
        let mut text = decode(&audio, false)?;
        if text.trim().is_empty() || suspect(&text, audio.len()) {
            // Never cache a bad preview as the final result.
            if !job.final_pass || job.cancel.load(Ordering::Relaxed) {
                return Ok(Update::Unchanged(job.take));
            }
            let alternative = decode(&audio, true)?;
            if !alternative.trim().is_empty() && !suspect(&alternative, audio.len()) {
                text = alternative;
            } else {
                text = clean_dictation(&text).join(" ");
                if suspect(&text, audio.len()) {
                    text.clear();
                }
            }
        }
        // Release can interrupt decoding between sentences. Never reuse
        // that partial result as a completed take.
        if !job.final_pass && !job.cancel.load(Ordering::Relaxed) {
            self.last = Some((job.take, range, text.clone()));
        }
        Ok(Update::Text(job.take, text, job.final_pass))
    }
}

fn worker(jobs: Receiver<Job>, updates: &Sender<Result<Update, String>>) -> Result<(), String> {
    let engine = Engine::load()?;
    let _ = updates.send(Ok(Update::Loaded));
    let mut cache = DecodeCache::default();
    for job in jobs {
        if job.cancel.load(Ordering::Relaxed) {
            continue;
        }
        let result = cache.run(&job, |audio, retry| {
            engine.decode(audio, &job.cancel, retry)
        });
        if job.cancel.load(Ordering::Relaxed) {
            continue;
        }
        if updates.send(Ok(result?)).is_err() {
            break;
        }
    }
    Ok(())
}

type AudioSender = Sender<Result<Vec<f32>, String>>;

// One thread owns the device from initialization to teardown. It sleeps
// between takes with the stream stopped. Each press gets a separate queue.
fn capture_worker(requests: Receiver<AudioSender>, updates: Sender<Result<Update, String>>) {
    let mic = match Microphone::open() {
        Ok(mic) => mic,
        Err(error) => {
            let _ = updates.send(Err(error));
            return;
        }
    };
    if updates.send(Ok(Update::MicReady)).is_err() {
        return;
    }
    for tx in requests {
        if tx.send(Ok(Vec::new())).is_err() {
            continue;
        }
        if !unsafe { voice_begin(mic.0) } {
            let _ = tx.send(Err("Cannot start microphone. Check input settings.".into()));
            continue;
        }
        let mut sent = 0;
        loop {
            let samples = mic.samples();
            if tx.send(Ok(samples[sent..].to_vec())).is_err() {
                break;
            }
            sent = samples.len();
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe { voice_pause(mic.0) };
    }
}

struct Capture {
    chunks: Receiver<Result<Vec<f32>, String>>,
    audio: Vec<f32>,
}

impl Capture {
    fn drain(&mut self) -> Result<(), String> {
        loop {
            match self.chunks.try_recv() {
                Ok(chunk) => self.audio.extend(chunk?),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err("Microphone disconnected".into()),
            }
        }
    }
}

enum Phase {
    Loading,
    Ready,
    Pressed(Instant, crate::composer::SpaceDraft, Capture),
    Recording(Capture, Instant, Meter),
    Finishing,
}

// Interpolate between successive 100 ms bars using the microphone clock.
const TICK: usize = RATE / 30;
const BAR: usize = TICK * 3;
const BARS: usize = 9;

// Keep only recent energy measurements. The meter never changes the
// microphone samples that are sent to TinyASR.
#[derive(Default)]
struct Meter {
    tick: usize,
    history: [f32; 30],
    peaks: [f32; BARS + 1],
    visible: [u8; BARS],
}

impl Meter {
    fn update(&mut self, samples: &[f32]) -> bool {
        let tick = samples.len() / TICK;
        if tick == self.tick {
            return false;
        }
        let bars = samples.len() / BAR;
        for i in self.tick / 3..bars {
            let chunk = &samples[i * BAR..(i + 1) * BAR];
            let power = chunk.iter().map(|x| x * x).sum::<f32>() / BAR as f32;
            let db = 10.0 * power.max(1e-10).log10();
            self.history[i % self.history.len()] = db;
            // Learn the quiet end of the last three seconds, leaving a 4 dB
            // margin for fan fluctuations and a lower bound for digital silence.
            let mut sorted = self.history;
            let n = (i + 1).min(sorted.len());
            let background = *sorted[..n].select_nth_unstable_by(n / 6, f32::total_cmp).1;
            let floor = (background + 4.0).max(-55.0);
            let peak = ((db - floor) / 24.0).clamp(0.0, 1.0);
            self.peaks.rotate_left(1);
            self.peaks[BARS] = 255.0 * peak;
        }
        self.tick = tick;
        let fraction = (tick % 3) as f32 / 3.0;
        let previous = self.visible;
        for (out, pair) in self.visible.iter_mut().zip(self.peaks.windows(2)) {
            *out = (pair[0] + (pair[1] - pair[0]) * fraction).round() as u8;
        }
        previous != self.visible
    }
}

pub struct Voice {
    requests: Sender<AudioSender>,
    prepared: bool,
    jobs: Sender<Job>,
    updates: Receiver<Result<Update, String>>,
    phase: Phase,
    take: u64,
    last: usize,
    cancel: Arc<AtomicBool>,
    decoding: bool,
    transcript: Transcript,
    pub releases: bool,
    repeat: Option<Instant>,
    empty: Option<Instant>,
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Voice {
    pub fn new() -> Self {
        let (jobs, rx) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        let (requests, captures) = mpsc::channel();
        let mic_updates = tx.clone();
        std::thread::spawn(move || capture_worker(captures, mic_updates));
        std::thread::spawn(move || {
            if let Err(error) = worker(rx, &tx) {
                let _ = tx.send(Err(error));
            }
        });
        Self {
            jobs,
            updates,
            requests,
            prepared: false,
            phase: Phase::Loading,
            take: 0,
            last: 0,
            cancel: Arc::default(),
            decoding: false,
            transcript: Transcript::default(),
            releases: true,
            repeat: None,
            empty: None,
        }
    }

    pub fn status(&self) -> Option<(&'static str, Option<[u8; BARS]>)> {
        match &self.phase {
            Phase::Loading => Some(("Preparing voice...", None)),
            Phase::Ready if self.empty.is_some() => {
                Some(("No speech detected · check mic / speak English", None))
            }
            Phase::Ready | Phase::Pressed(..) => None,
            Phase::Recording(_, _, meter) => Some(("● Recording", Some(meter.visible))),
            Phase::Finishing => Some(("Finalizing…", None)),
        }
    }

    pub fn ready(&self) -> bool {
        matches!(self.phase, Phase::Ready)
    }

    pub fn busy(&self) -> bool {
        self.empty.is_some() || !matches!(self.phase, Phase::Ready)
    }

    pub fn preview(&self, input: &Composer) -> Option<Composer> {
        matches!(self.phase, Phase::Recording(..) | Phase::Finishing)
            .then(|| input.voice_preview(&self.transcript.visible))
    }

    pub fn press(&mut self, input: &mut Composer) {
        self.empty = None;
        let (tx, chunks) = mpsc::channel();
        let _ = self.requests.send(tx);
        self.phase = Phase::Pressed(
            Instant::now(),
            input.space_draft(),
            Capture {
                chunks,
                audio: Vec::new(),
            },
        );
        input.insert([' ']);
    }

    fn record(&mut self, input: &mut Composer) {
        if let Phase::Pressed(start, draft, mic) = std::mem::replace(&mut self.phase, Phase::Ready)
        {
            input.restore_spaces(draft);
            self.phase = Phase::Recording(mic, start, Meter::default());
        }
    }

    fn finish(&mut self) {
        if let Phase::Recording(mut mic, ..) = std::mem::replace(&mut self.phase, Phase::Finishing)
        {
            let _ = mic.drain();
            let audio = mic.audio;
            self.cancel.store(true, Ordering::Relaxed);
            self.cancel = Arc::default();
            let _ = self.jobs.send(Job {
                cancel: self.cancel.clone(),
                take: self.take,
                audio,
                final_pass: true,
            });
        }
    }

    fn reset(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.repeat = None;
        self.phase = Phase::Ready;
        self.take += 1;
        self.last = 0;
        self.decoding = false;
        self.transcript = Transcript::default();
    }

    pub fn handle(&mut self, event: &Event, input: &mut Composer) -> bool {
        if matches!(self.phase, Phase::Ready | Phase::Loading) {
            return false;
        }
        if let Phase::Pressed(start, draft, _) = &mut self.phase {
            match event {
                Event::Key(key)
                    if key.code == KeyCode::Char(' ')
                        && key.modifiers.is_empty()
                        && key.kind != KeyEventKind::Release =>
                {
                    let now = Instant::now();
                    if self.repeat.is_some_and(|last| last.elapsed() <= REPEAT_GAP) {
                        self.record(input);
                        self.repeat = Some(now);
                        return true;
                    }
                    if start.elapsed() > FIRST_REPEAT || self.repeat.is_some() {
                        *draft = input.space_draft();
                        self.repeat = None;
                    } else {
                        self.repeat = Some(now);
                    }
                    *start = now;
                    input.insert([' ']);
                    return true;
                }
                Event::Key(key)
                    if key.kind == KeyEventKind::Release && key.code != KeyCode::Char(' ') =>
                {
                    return false;
                }
                Event::Resize(..) | Event::FocusGained => return false,
                _ => {
                    self.phase = Phase::Ready;
                    self.repeat = None;
                    return false;
                }
            }
        }
        if matches!(event, Event::FocusLost) {
            self.reset();
            return false;
        }
        if matches!(event, Event::Mouse(mouse) if matches!(mouse.kind,
            crossterm::event::MouseEventKind::ScrollUp | crossterm::event::MouseEventKind::ScrollDown))
            || matches!(event, Event::Key(key) if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown))
        {
            return false;
        }
        let Event::Key(key) = event else {
            return matches!(event, Event::Mouse(_) | Event::Paste(_));
        };
        if key.kind != KeyEventKind::Release
            && (key.code == KeyCode::Esc
                || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL))
        {
            self.reset();
            return true;
        }
        if key.code == KeyCode::Char(' ') && matches!(self.phase, Phase::Recording(..)) {
            if key.kind == KeyEventKind::Release {
                self.finish();
            } else {
                self.repeat = Some(Instant::now());
            }
        }
        true
    }

    pub fn poll(&mut self, input: &mut Composer) -> Result<bool, String> {
        let result = self.poll_updates(input);
        // Preserve the released draft even if the decoder exits. Still surface
        // the error so the UI can report it and shut voice down.
        if result.is_err() && matches!(self.phase, Phase::Finishing) {
            input.dictate(&self.transcript.visible);
            self.reset();
        }
        result
    }

    fn poll_updates(&mut self, input: &mut Composer) -> Result<bool, String> {
        let mut changed = false;
        loop {
            let update = match self.updates.try_recv() {
                Ok(update) => update?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err("Decoder disconnected".into()),
            };
            match update {
                Update::Loaded | Update::MicReady => {
                    if self.prepared {
                        self.phase = Phase::Ready;
                    }
                    self.prepared = true;
                }
                Update::Unchanged(id) if id == self.take => {
                    self.decoding = false;
                    continue;
                }
                Update::Text(id, text, final_pass)
                    if id == self.take
                        && (final_pass
                            || !matches!(self.phase, Phase::Finishing)
                            || self.transcript.visible.is_empty()) =>
                {
                    self.decoding = false;
                    self.transcript.update(&text, final_pass);
                    if final_pass {
                        self.empty = self.transcript.visible.is_empty().then(Instant::now);
                        if self.empty.is_none() {
                            input.dictate(&self.transcript.visible);
                        }
                        self.reset();
                    }
                }
                _ => continue,
            }
            changed = true;
        }
        if self
            .empty
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(3))
        {
            self.empty = None;
            changed = true;
        }
        if let Phase::Pressed(start, ..) = &self.phase {
            if self.releases && start.elapsed() >= HOLD {
                self.record(input);
                changed = true;
            } else if start.elapsed() > FIRST_REPEAT {
                self.phase = Phase::Ready;
                self.repeat = None;
            }
        }
        if let Phase::Recording(mic, start, meter) = &mut self.phase {
            mic.drain()?;
            let samples = &mic.audio;
            if samples.is_empty() && start.elapsed() >= Duration::from_secs(10) {
                return Err("Microphone is not delivering audio".into());
            }
            changed |= meter.update(samples);
            let released =
                !self.releases && self.repeat.is_some_and(|last| last.elapsed() >= REPEAT_GAP);
            // Slower decoders skip intermediate snapshots while a preview is in flight.
            let interval = RATE / 2;
            if released || start.elapsed() >= Duration::from_secs(120) {
                self.finish();
                changed = true;
            } else if !self.decoding && samples.len() >= self.last + interval {
                self.last = samples.len();
                self.decoding = true;
                let _ = self.jobs.send(Job {
                    cancel: self.cancel.clone(),
                    take: self.take,
                    audio: samples.to_vec(),
                    final_pass: false,
                });
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    #[test]
    fn gate_rejects_steady_fan_and_click_but_keeps_quiet_activity() {
        let mut audio = vec![0.0; RATE * 4];
        assert!(speech_region(&audio).is_none());
        for (i, sample) in audio.iter_mut().enumerate() {
            *sample = 0.003 * (i as f32 * 0.073).sin();
        }
        audio[200] = 0.8;
        assert!(speech_region(&audio).is_none());
        for sample in &mut audio[RATE * 2..RATE * 2 + RATE / 5] {
            *sample *= 3.0;
        }
        let region = speech_region(&audio).unwrap();
        assert_eq!(region, RATE * 17 / 10..RATE * 5 / 2);
    }

    #[test]
    fn loops_never_enter_preview_or_final_text() {
        let prefix = "This has been the best gift I ever see on Sunday. This shitty day.";
        let text = format!("{prefix} {}{}", "and ".repeat(110), ". ".repeat(120));
        let mut transcript = Transcript::default();
        for finished in [false, false, true] {
            transcript.update(&text, finished);
            assert!(prefix.starts_with(&transcript.visible));
            if finished {
                assert_eq!(transcript.visible, prefix);
            }
        }
        assert_eq!(
            clean_dictation("very very good go go go").join(" "),
            "very very good go go go"
        );
        assert_eq!(
            clean_dictation(&format!("please {}today", "try again ".repeat(6))).join(" "),
            "please try again today"
        );
    }

    #[test]
    fn recurring_variant_does_not_leak_into_the_draft() {
        let phrase = "Turn 8 for the rougher. ";
        let block = format!("{}TURN 8 for the rougher, rough night. ", phrase.repeat(5));
        let text = format!(
            "I finished the draft. {}{}",
            block.repeat(3),
            phrase.repeat(2)
        );
        assert!(suspect(&text, RATE * 60));
        assert_eq!(clean_dictation(&text).join(" "), "I finished the draft.");
        for normal in [
            "I meant to say it. I meant to say it. I meant to say it.",
            "Go go go! Turn left, turn left, then stop.",
            "Turn 8 for the first. Turn 8 for the second. Turn 8 for the third.",
        ] {
            assert!(!suspect(normal, RATE * 10));
            assert_eq!(clean_dictation(normal).join(" "), normal);
        }
    }

    #[test]
    fn retry_only_suspect_finals_and_keep_valid_speech_if_both_loop() {
        let mut job = Job {
            take: 7,
            audio: vec![0.; RATE * 2],
            final_pass: false,
            cancel: Arc::default(),
        };
        job.audio[RATE / 2..RATE].fill(0.1);
        let bad = format!("Keep this. {}", "Turn 8 for the rougher. ".repeat(8));
        let mut cache = DecodeCache::default();
        let preview = cache
            .run(&job, |_, retry| {
                assert!(!retry);
                Ok(bad.clone())
            })
            .unwrap();
        assert!(matches!(preview, Update::Unchanged(7)));
        job.final_pass = true;
        for (alternative, expected) in [
            ("Keep this. More speech.", "Keep this. More speech."),
            (bad.as_str(), "Keep this."),
        ] {
            let mut passes = Vec::new();
            let result = cache
                .run(&job, |_, retry| {
                    passes.push(retry);
                    Ok(if retry {
                        alternative.into()
                    } else {
                        bad.clone()
                    })
                })
                .unwrap();
            assert_eq!(passes, [false, true]);
            assert!(matches!(result, Update::Text(7, text, true) if text == expected));
        }
    }

    #[test]
    fn quiet_speech_is_amplified_and_empty_finals_retry() {
        let mut job = Job {
            take: 1,
            audio: vec![0.; RATE],
            final_pass: true,
            cancel: Arc::default(),
        };
        job.audio[RATE / 4..RATE / 2].fill(0.0007);
        let result = DecodeCache::default()
            .run(&job, |audio, retry| {
                assert!(audio.iter().any(|&v| v > 0.01));
                Ok(if retry { "hello".into() } else { String::new() })
            })
            .unwrap();
        assert!(matches!(result, Update::Text(1, text, true) if text == "hello"));
    }

    #[test]
    fn short_noise_bursts_and_long_pauses() {
        let mut audio = vec![0.; RATE * 4];
        audio[RATE..RATE + RATE * 8 / 100].fill(0.2);
        assert!(speech_region(&audio).is_none());
        audio[..RATE].fill(0.003);
        audio[3 * RATE..].fill(0.004);
        let compact = shorten_pauses(&audio);
        assert_eq!(compact.len(), RATE * 26 / 10 + RATE * 8 / 100);
        assert_eq!(&compact[..RATE], &audio[..RATE]);
        assert_eq!(&compact[compact.len() - RATE..], &audio[3 * RATE..]);
        assert_eq!(shorten_pauses(&compact), compact);
    }

    #[test]
    fn dictation_spells_eirene_in_previews_and_final_text() {
        let mut transcript = Transcript::default();
        transcript.update("Hey Irene, open irene’s settings.", false);
        #[cfg(windows)]
        assert_eq!(transcript.visible, "Hey Eirene, open Eirene’s settings.");
        #[cfg(not(windows))]
        assert_eq!(
            transcript.draft.join(" "),
            "Hey Eirene, open Eirene’s settings."
        );
        transcript.update("Hey eirene, open IRENE’s settings right now.", false);
        assert!(transcript.visible.starts_with("Hey Eirene, open Eirene’s"));
        transcript.update("Hey IRENE, open Eirene’s settings. Irene2 irene_test", true);
        assert_eq!(
            transcript.visible,
            "Hey Eirene, open Eirene’s settings. Irene2 irene_test"
        );
    }

    #[test]
    fn pauses_reuse_inference_without_confirming_a_guess() {
        let mut job = Job {
            take: 3,
            audio: vec![0.; RATE * 2],
            final_pass: false,
            cancel: Arc::default(),
        };
        job.audio[RATE / 2..RATE].fill(0.1);
        let mut cache = DecodeCache::default();
        assert!(matches!(
            cache
                .run(&job, |_, _| Ok("unexpected words ".repeat(100)))
                .unwrap(),
            Update::Unchanged(3)
        ));
        cache.run(&job, |_, _| Ok("hello".into())).unwrap();
        job.audio.extend(vec![0.; RATE]);
        assert!(matches!(
            cache.run(&job, |_, _| panic!()).unwrap(),
            Update::Unchanged(3)
        ));
        job.final_pass = true;
        assert!(
            matches!(cache.run(&job, |_, _| panic!()).unwrap(), Update::Text(3,s,true) if s=="hello")
        );
        job.take += 1;
        assert!(
            matches!(cache.run(&job, |_, _| Ok("new".into())).unwrap(), Update::Text(4,s,true) if s=="new")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn stable_across_revisions() {
        let mut a = Transcript::default();
        a.update("Please check the test file", false);
        assert!(a.visible.is_empty());
        a.update("Please check the code now", false);
        assert_eq!(a.visible, "Please check the");
        a.update(&"unrelated hallucination ".repeat(200), false);
        assert_eq!(a.visible, "Please check the");
        a.update("Please double check the code now please", false);
        assert_eq!(a.visible, "Please check the");
        a.update("Please double check the code now please.", true);
        assert_eq!(a.visible, "Please double check the code now please.");
        assert!(a.draft.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn short_preview_survives_silence_and_final_can_correct_it() {
        let mut a = Transcript::default();
        a.update("Hello", false);
        assert_eq!(a.visible, "Hello");
        a.update("", false);
        assert_eq!(a.visible, "Hello");
        a.update("Hello there", false);
        assert_eq!(a.visible, "Hello there");
        a.update("Hello their team.", true);
        assert_eq!(a.visible, "Hello their team.");
        a.update("", true);
        assert_eq!(a.visible, "Hello their team.");
    }

    #[test]
    fn preview_leaves_original_intact_and_wraps_gray_text() {
        let mut input = Composer::default();
        input.insert("Hey".chars());
        let view = input.voice_preview("this now");
        assert_eq!(view.selected_text().as_deref(), Some("this now"));
        let spans = view.selected_bytes(6, 0, 4);
        assert_eq!(spans.iter().flatten().count(), 2);
        assert_eq!(input.take(), "Hey");
    }

    #[test]
    fn waveform_tracks_the_latest_audio_and_fits_the_border() {
        let mut meter = Meter::default();
        let mut audio = vec![0.0; BAR * 3];
        audio[BAR * 2..].fill(0.5);
        audio.extend([0.0; TICK]);
        assert!(meter.update(&audio));
        assert_eq!(meter.visible[BARS - 1], 85);
        audio.extend([0.0; TICK]);
        assert!(meter.update(&audio));
        assert_eq!(meter.visible[BARS - 1], 170);
        audio.extend([0.0; TICK]);
        assert!(meter.update(&audio));
        assert_eq!(&meter.visible[BARS - 2..], &[0, 255]);
        assert!(!meter.update(&audio));
    }

    #[test]
    fn steady_fan_stays_at_baseline_and_speech_rises_then_settles() {
        let mut meter = Meter::default();
        let mut samples = Vec::new();
        for i in 0..40 {
            samples.extend([if i % 2 == 0 { 0.016 } else { 0.02 }; BAR]);
            assert!(!meter.update(&samples));
        }
        assert_eq!(meter.visible, [0; BARS]);
        samples.extend([0.15; BAR * 2]);
        assert!(meter.update(&samples));
        assert!(meter.visible[BARS - 1] > 120);
        samples.extend([0.016; BAR * (BARS + 1)]);
        assert!(meter.update(&samples));
        assert_eq!(meter.visible, [0; BARS]);
    }

    fn ready_voice(jobs: Sender<Job>, updates: Receiver<Result<Update, String>>) -> Voice {
        Voice {
            jobs,
            updates,
            requests: mpsc::channel().0,
            prepared: true,
            phase: Phase::Ready,
            take: 0,
            last: 0,
            cancel: Arc::default(),
            decoding: false,
            transcript: Transcript::default(),
            releases: true,
            repeat: None,
            empty: None,
        }
    }

    #[cfg(windows)]
    #[test]
    fn cpu_previews_show_first_result_without_changing_input() {
        let (jobs, rx) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        let mut voice = ready_voice(jobs, updates);
        let mut input = Composer::default();
        input.insert("Hello".chars());
        let (audio, chunks) = mpsc::channel();
        voice.phase = Phase::Recording(
            Capture {
                chunks,
                audio: vec![],
            },
            Instant::now(),
            Meter::default(),
        );
        audio.send(Ok(vec![0.1; RATE / 2])).unwrap();
        voice.poll(&mut input).unwrap();
        let first = rx.try_recv().unwrap();
        assert!(!first.final_pass);
        audio.send(Ok(vec![0.2; RATE])).unwrap();
        voice.poll(&mut input).unwrap();
        assert!(rx.try_recv().is_err());
        tx.send(Ok(Update::Text(first.take, "check".into(), false)))
            .unwrap();
        voice.poll(&mut input).unwrap();
        assert_eq!(
            voice.preview(&input).unwrap().selected_text().as_deref(),
            Some("check")
        );
        let next = rx.try_recv().unwrap();
        assert!(!next.final_pass);
        assert_eq!(next.audio.len(), RATE * 3 / 2);
        tx.send(Ok(Update::Text(
            next.take,
            "check this new draft".into(),
            false,
        )))
        .unwrap();
        voice.poll(&mut input).unwrap();
        let preview = voice.preview(&input).unwrap();
        assert_eq!(
            preview.selected_text().as_deref(),
            Some("check this new draft")
        );
        assert_eq!(input.take(), "Hello");
    }

    #[test]
    fn hold_uses_key_down_audio_without_waiting_for_repeat_or_device_open() {
        let (jobs, rx) = mpsc::channel();
        let (_tx, updates) = mpsc::channel();
        let mut voice = ready_voice(jobs, updates);
        let (requests, captures) = mpsc::channel();
        voice.requests = requests;
        let mut input = Composer::default();
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(' '),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        voice.press(&mut input);
        let tap = captures.try_recv().unwrap();
        tap.send(Ok(vec![0.9])).unwrap();
        assert!(!voice.handle(&release, &mut input));
        assert!(tap.send(Ok(vec![])).is_err());
        assert_eq!(input.take(), " ");
        voice.press(&mut input);
        let audio = captures.try_recv().unwrap();
        audio.send(Ok(vec![0.1])).unwrap();
        if let Phase::Pressed(start, ..) = &mut voice.phase {
            *start -= HOLD;
        }
        assert!(voice.poll(&mut input).unwrap());
        assert!(voice.status().unwrap().0.contains("Recording"));
        audio.send(Ok(vec![0.2])).unwrap();
        assert!(voice.handle(&release, &mut input));
        let job = rx.try_recv().unwrap();
        assert!(job.final_pass);
        assert_eq!(job.audio, [0.1, 0.2]);
        assert_eq!(input.take(), "");
    }

    #[test]
    fn second_release_keeps_its_preview_once_and_never_reuses_it() {
        let (jobs, rx) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        let mut voice = ready_voice(jobs, updates);
        let (requests, captures) = mpsc::channel();
        voice.requests = requests;
        let mut input = Composer::default();
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(' '),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        for (i, result) in ["First sentence.", "  ", "", "Last sentence."]
            .iter()
            .enumerate()
        {
            voice.press(&mut input);
            let audio = captures.try_recv().unwrap();
            audio.send(Ok(vec![0.1; RATE / 2])).unwrap();
            voice.record(&mut input);
            voice.poll(&mut input).unwrap();
            let preview = rx.try_recv().unwrap();
            if i == 1 {
                for text in ["Ask Irene for help", "Ask Irene for help today"] {
                    if !cfg!(windows) || text.ends_with("today") {
                        tx.send(Ok(Update::Text(preview.take, text.into(), false)))
                            .unwrap();
                    }
                }
                voice.poll(&mut input).unwrap();
                assert!(
                    voice
                        .preview(&input)
                        .unwrap()
                        .take()
                        .starts_with("First sentence. Ask Eirene")
                );
            }
            assert!(voice.handle(&release, &mut input));
            let job = rx.try_recv().unwrap();
            assert!(job.final_pass);
            assert!(preview.cancel.load(Ordering::Relaxed));
            if i == 1 {
                tx.send(Ok(Update::Text(job.take, "late".into(), false)))
                    .unwrap();
            }
            tx.send(Ok(Update::Text(job.take, result.to_string(), true)))
                .unwrap();
            voice.poll(&mut input).unwrap();
            assert!(voice.ready());
            assert_eq!(voice.empty.is_some(), i == 2);
        }
        assert_eq!(
            input.take(),
            "First sentence. Ask Eirene for help today Last sentence."
        );
    }

    #[test]
    fn interrupted_preview_is_not_cached_as_the_final_decode() {
        let mut cache = DecodeCache::default();
        let mut job = Job {
            take: 1,
            audio: vec![0.; RATE * 2],
            final_pass: false,
            cancel: Arc::default(),
        };
        job.audio[RATE / 2..RATE].fill(0.1);
        cache
            .run(&job, |_, _| {
                job.cancel.store(true, Ordering::Relaxed);
                Ok("partial".into())
            })
            .unwrap();
        job.cancel = Arc::default();
        job.final_pass = true;
        let update = cache.run(&job, |_, _| Ok("complete".into())).unwrap();
        assert!(matches!(update, Update::Text(1, text, true) if text == "complete"));
    }

    #[test]
    fn tap_cancel_and_stale_results() {
        let (jobs, _rx) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        let mut voice = ready_voice(jobs, updates);
        let mut input = Composer::default();
        input.insert("Hello".chars());
        voice.press(&mut input);
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(' '),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        // Kitty sends plain repeated Space presses and a distinct release.
        let repeated = Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(voice.status().is_none());
        assert!(!voice.handle(&release, &mut input));
        assert!(!voice.handle(&release, &mut input));
        voice.phase = Phase::Finishing;
        voice.transcript.update("check this first draft", false);
        voice.transcript.update("check this new draft", false);
        assert_eq!(
            voice.preview(&input).unwrap().take(),
            if cfg!(windows) {
                "Hello check this new draft"
            } else {
                "Hello check this"
            }
        );
        let old = voice.take;
        voice.handle(&Event::FocusLost, &mut input);
        tx.send(Ok(Update::Text(old, "discard".into(), true)))
            .unwrap();
        voice.phase = Phase::Finishing;
        tx.send(Ok(Update::Text(voice.take, "world.".into(), true)))
            .unwrap();
        voice.poll(&mut input).unwrap();
        assert_eq!(input.take(), "Hello world.");
        assert!(!voice.busy());
        voice.releases = false;
        voice.press(&mut input);
        assert!(voice.status().is_none());
        if let Phase::Pressed(start, ..) = &mut voice.phase {
            *start -= Duration::from_secs(2);
        }
        voice.poll(&mut input).unwrap();
        assert!(voice.ready());
        assert_eq!(input.take(), " ");
        input.insert("original".chars());
        input.select_all();
        voice.press(&mut input);
        assert!(input.range().is_none());
        assert!(voice.handle(&repeated, &mut input));
        assert!(matches!(voice.phase, Phase::Pressed(..)));
        assert!(voice.handle(&repeated, &mut input));
        assert!(matches!(voice.phase, Phase::Recording(..)));
        assert_eq!(input.selected_text().as_deref(), Some("original"));
        voice.handle(&Event::FocusLost, &mut input);
        assert!(voice.repeat.is_none());
        assert!(voice.ready());
    }

    #[test]
    #[ignore = "runs native inference on the upstream speech sample"]
    fn tinyasr_transcribes_speech() {
        let wav = include_bytes!("../tests/jfk.wav");
        let start = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples: Vec<_> = wav[start..]
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.)
            .collect();
        let engine = Engine::load().unwrap();
        let mut transcript = Transcript::default();
        for end in [RATE * 4, RATE * 7, samples.len()] {
            let final_pass = end == samples.len();
            let started = Instant::now();
            let text = engine
                .decode(
                    &samples[speech_region(&samples[..end]).unwrap()],
                    &AtomicBool::new(false),
                    false,
                )
                .unwrap();
            eprintln!("final={final_pass} {:?} {text}", started.elapsed());
            transcript.update(&text, final_pass);
        }
        let text = transcript.visible.to_lowercase();
        assert!(text.contains("country"), "{text}");
        let retry = engine
            .decode(&samples, &AtomicBool::new(false), true)
            .unwrap();
        assert!(retry.to_lowercase().contains("country"), "{retry}");
    }
}
