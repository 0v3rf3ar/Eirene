//! Offline push-to-talk. The UI owns capture and a single worker owns Whisper.
//! Only a completed take enters the editable composer.
use crate::composer::Composer;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::ffi::{CStr, c_char, c_void};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const TINY: &[u8] = include_bytes!("../assets/voice/tiny.en-q5_1.bin.zst");
const RATE: usize = 16000;
const HOLD: Duration = Duration::from_millis(160);

unsafe extern "C" {
    fn voice_start() -> *mut c_void;
    fn voice_samples(mic: *mut c_void, samples: *mut *const f32) -> usize;
    fn voice_stop(mic: *mut c_void);
    fn voice_load(bytes: *mut u8, len: usize) -> *mut c_void;
    fn voice_decode(
        ctx: *mut c_void,
        data: *const f32,
        len: i32,
        threads: i32,
        abort: extern "C" fn(*mut c_void) -> bool,
        cancel: *mut c_void,
    ) -> i32;
    fn whisper_full_get_segment_text(ctx: *mut c_void, index: i32) -> *const c_char;
    fn whisper_free(ctx: *mut c_void);
}

struct Microphone(*mut c_void);

impl Microphone {
    fn start() -> Result<Self, String> {
        // The native capture owns its device and callback buffer until voice_stop.
        let ptr = unsafe { voice_start() };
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

extern "C" fn cancelled(ptr: *mut c_void) -> bool {
    // The calling job owns the flag until the synchronous decode returns.
    unsafe { &*ptr.cast::<AtomicBool>() }.load(Ordering::Relaxed)
}

struct Engine(*mut c_void);

// Compare 20 ms frames against nearby quiet frames so the gate follows mic
// gain and fan speed. Require 60 ms of activity to reject isolated clicks.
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
        let threshold = (4.0 * floor).max(0.001_f32.powi(2));
        for (i, run) in frames.windows(3).enumerate() {
            if run.iter().all(|&p| p > threshold) {
                let index = end - frames.len() + i;
                first.get_or_insert(index);
                last = index + 3;
            }
        }
        if end == power.len() {
            break;
        }
    }
    // Leave room for soft consonants at either end.
    Some(first?.saturating_sub(15) * FRAME..audio.len().min((last + 15) * FRAME))
}

// Keep the existing budget on small machines. On larger systems leave
// roughly a third of the parallelism available for the UI and other work.
// Extra workers have diminishing returns on short encoder windows.
fn decode_threads(available: usize, samples: usize) -> usize {
    let budget = (available - available / 3).max(4).min(available);
    budget.min(if samples < 2 * RATE { 6 } else { 10 })
}

impl Engine {
    fn load() -> Result<Self, String> {
        let mut bytes = zstd::bulk::decompress(TINY, 32_166_155).map_err(|e| e.to_string())?;
        // whisper_init_from_buffer copies weights during initialization.
        let ctx = unsafe { voice_load(bytes.as_mut_ptr(), bytes.len()) };
        if ctx.is_null() {
            return Err("Could not load Whisper Tiny English".into());
        }
        Ok(Self(ctx))
    }

    fn decode(&mut self, audio: &[f32], cancel: &AtomicBool) -> Result<String, String> {
        if audio.is_empty() {
            return Ok(String::new());
        }
        let available = std::thread::available_parallelism().map_or(2, usize::from);
        let threads = decode_threads(available, audio.len());
        // The worker has exclusive access. Copy segment text before the next decode.
        let count = unsafe {
            voice_decode(
                self.0,
                audio.as_ptr(),
                audio.len() as i32,
                threads as i32,
                cancelled,
                std::ptr::from_ref(cancel).cast_mut().cast(),
            )
        };
        if count < 0 {
            return Err("Whisper could not transcribe this recording".into());
        }
        let mut text = String::new();
        for index in 0..count {
            unsafe {
                let ptr = whisper_full_get_segment_text(self.0, index);
                if !ptr.is_null() {
                    text.push_str(&CStr::from_ptr(ptr).to_string_lossy());
                }
            }
        }
        Ok(crate::terminal_text(&text))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { whisper_free(self.0) };
    }
}

#[derive(Default)]
struct Agreement {
    visible: String,
    draft: Vec<String>,
}

// Remove the cycles already emitted before Whisper blocked a loop.
// Do this before agreement so previews cannot lock in the repetitions.
fn clean_dictation(text: &str) -> Vec<String> {
    let words: Vec<_> = text.split_whitespace().collect();
    let mut result: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let mut next = i + 1;
        for width in 1..=8.min((words.len() - i) / 6) {
            let phrase = &words[i..i + width];
            let mut end = i + width;
            while end + width <= words.len()
                && phrase
                    .iter()
                    .zip(&words[end..])
                    .all(|(a, b)| a.eq_ignore_ascii_case(b))
            {
                end += width;
            }
            if end >= i + 6 * width {
                let after_sentence = result.last().is_some_and(|s| s.ends_with(['.', '!', '?']));
                if after_sentence
                    && !words[end..]
                        .iter()
                        .any(|w| w.contains(char::is_alphanumeric))
                {
                    return result;
                }
                if phrase.iter().any(|w| w.contains(char::is_alphanumeric)) {
                    result.extend(phrase.iter().map(|w| w.to_string()));
                }
                next = end;
                break;
            }
        }
        if next == i + 1 {
            result.push(words[i].to_owned());
        }
        i = next;
    }
    result
}

impl Agreement {
    fn update(&mut self, text: &str, final_pass: bool) {
        static NAME: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)\birene\b").unwrap());
        let text = NAME.replace_all(text, "Eirene");
        let words = clean_dictation(&text);
        if final_pass {
            // The final pass covers the entire take and can correct earlier guesses.
            self.visible = words.join(" ");
            self.draft.clear();
            return;
        }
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

struct Job {
    cancel: Arc<AtomicBool>,
    take: u64,
    audio: Vec<f32>,
    final_pass: bool,
}

enum Update {
    Loaded,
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
        decode: impl FnOnce(&[f32]) -> Result<String, String>,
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
        let text = decode(&job.audio[range.clone()])?;
        if !job.final_pass {
            // Reject implausibly dense previews before they can enter agreement.
            let seconds = range.len().div_ceil(RATE);
            if text.split_whitespace().count() > 6 * seconds + 4 || text.len() > 80 * seconds + 64 {
                return Ok(Update::Unchanged(job.take));
            }
            self.last = Some((job.take, range, text.clone()));
        }
        Ok(Update::Text(job.take, text, job.final_pass))
    }
}

fn worker(jobs: Receiver<Job>, updates: &Sender<Result<Update, String>>) -> Result<(), String> {
    let mut engine = Engine::load()?;
    let _ = updates.send(Ok(Update::Loaded));
    let mut cache = DecodeCache::default();
    for job in jobs {
        if job.cancel.load(Ordering::Relaxed) {
            continue;
        }
        let result = cache.run(&job, |audio| engine.decode(audio, &job.cancel));
        if job.cancel.load(Ordering::Relaxed) {
            continue;
        }
        if updates.send(Ok(result?)).is_err() {
            break;
        }
    }
    Ok(())
}

enum Phase {
    Loading,
    Ready,
    Pressed(Instant),
    Recording(Microphone, Instant, Meter),
    Finishing,
}

// Interpolate between successive 100 ms bars using the microphone clock.
const TICK: usize = RATE / 30;
const BAR: usize = TICK * 3;
const BARS: usize = 9;

// Keep only recent energy measurements. The meter never changes the
// microphone samples that are sent to Whisper.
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
    jobs: Sender<Job>,
    updates: Receiver<Result<Update, String>>,
    phase: Phase,
    take: u64,
    last: usize,
    cancel: Arc<AtomicBool>,
    decoding: bool,
    transcript: Agreement,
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
        std::thread::spawn(move || {
            if let Err(error) = worker(rx, &tx) {
                let _ = tx.send(Err(error));
            }
        });
        Self {
            jobs,
            updates,
            phase: Phase::Loading,
            take: 0,
            last: 0,
            cancel: Arc::default(),
            decoding: false,
            transcript: Agreement::default(),
        }
    }

    pub fn status(&self) -> Option<(&'static str, Option<[u8; BARS]>)> {
        match &self.phase {
            Phase::Loading => Some(("Loading Tiny.en…", None)),
            Phase::Ready | Phase::Pressed(_) => None,
            Phase::Recording(_, _, meter) => Some(("● Recording", Some(meter.visible))),
            Phase::Finishing => Some(("Finalizing…", None)),
        }
    }

    pub fn ready(&self) -> bool {
        matches!(self.phase, Phase::Ready)
    }

    pub fn busy(&self) -> bool {
        !matches!(self.phase, Phase::Ready)
    }

    pub fn preview(&self, input: &Composer) -> Option<Composer> {
        matches!(self.phase, Phase::Recording(..) | Phase::Finishing)
            .then(|| input.voice_preview(&self.transcript.visible))
    }

    pub fn press(&mut self) {
        if matches!(self.phase, Phase::Ready) {
            self.phase = Phase::Pressed(Instant::now());
        }
    }

    fn finish(&mut self) {
        if let Phase::Recording(mic, ..) = std::mem::replace(&mut self.phase, Phase::Finishing) {
            let audio = mic.samples().to_vec();
            drop(mic);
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
        self.phase = Phase::Ready;
        self.take += 1;
        self.last = 0;
        self.decoding = false;
        self.transcript = Agreement::default();
    }

    pub fn handle(&mut self, event: &Event, input: &mut Composer) -> bool {
        if matches!(self.phase, Phase::Ready | Phase::Loading) {
            return false;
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
        if key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.reset();
            return true;
        }
        if key.code == KeyCode::Char(' ') {
            if key.kind == KeyEventKind::Release {
                match self.phase {
                    Phase::Pressed(_) => {
                        input.insert([' ']);
                        self.reset();
                    }
                    Phase::Recording(..) => self.finish(),
                    _ => {}
                }
            }
            return true;
        }
        if matches!(self.phase, Phase::Pressed(_)) && key.kind == KeyEventKind::Press {
            input.insert([' ']);
            self.reset();
            return false;
        }
        true
    }

    pub fn poll(&mut self, input: &mut Composer) -> Result<bool, String> {
        let mut changed = false;
        loop {
            let update = match self.updates.try_recv() {
                Ok(update) => update?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err("Decoder disconnected".into()),
            };
            match update {
                Update::Loaded => self.phase = Phase::Ready,
                Update::Unchanged(id) if id == self.take => {
                    self.decoding = false;
                    continue;
                }
                Update::Text(id, text, final_pass)
                    if id == self.take
                        && (final_pass || !matches!(self.phase, Phase::Finishing)) =>
                {
                    self.decoding = false;
                    self.transcript.update(&text, final_pass);
                    if final_pass {
                        input.dictate(&self.transcript.visible);
                        self.reset();
                    }
                }
                _ => continue,
            }
            changed = true;
        }
        if let Phase::Pressed(start) = self.phase
            && start.elapsed() >= HOLD
        {
            self.phase = Phase::Recording(Microphone::start()?, Instant::now(), Meter::default());
            changed = true;
        }
        if let Phase::Recording(mic, start, meter) = &mut self.phase {
            let samples = mic.samples();
            changed |= meter.update(samples);
            if start.elapsed() >= Duration::from_secs(120) {
                self.finish();
                changed = true;
            } else if !self.decoding && samples.len() >= self.last + RATE * 3 / 4 {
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
        let mut transcript = Agreement::default();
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
    fn dictation_spells_eirene_in_previews_and_final_text() {
        let mut transcript = Agreement::default();
        transcript.update("Hey Irene, open irene’s settings.", false);
        assert_eq!(
            transcript.draft.join(" "),
            "Hey Eirene, open Eirene’s settings."
        );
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
                .run(&job, |_| Ok("unexpected words ".repeat(100)))
                .unwrap(),
            Update::Unchanged(3)
        ));
        cache.run(&job, |_| Ok("hello".into())).unwrap();
        job.audio.extend(vec![0.; RATE]);
        assert!(matches!(
            cache.run(&job, |_| panic!()).unwrap(),
            Update::Unchanged(3)
        ));
        job.final_pass = true;
        assert!(
            matches!(cache.run(&job, |_| panic!()).unwrap(), Update::Text(3,s,true) if s=="hello")
        );
        job.take += 1;
        assert!(
            matches!(cache.run(&job, |_| Ok("new".into())).unwrap(), Update::Text(4,s,true) if s=="new")
        );
    }

    #[test]
    fn stable_across_revisions() {
        let mut a = Agreement::default();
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
    fn decoder_scales_with_available_parallelism_and_clip_length() {
        for available in 1..=4 {
            assert_eq!(decode_threads(available, RATE * 10), available);
        }
        assert_eq!(decode_threads(8, RATE * 10), 6);
        assert_eq!(decode_threads(12, RATE * 10), 8);
        assert_eq!(decode_threads(22, RATE), 6);
        assert_eq!(decode_threads(22, RATE * 10), 10);
        assert_eq!(decode_threads(64, RATE * 10), 10);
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

    #[test]
    fn tap_cancel_and_stale_results() {
        let (jobs, _rx) = mpsc::channel();
        let (tx, updates) = mpsc::channel();
        let mut voice = Voice {
            jobs,
            updates,
            phase: Phase::Ready,
            take: 0,
            last: 0,
            cancel: Arc::default(),
            decoding: false,
            transcript: Agreement::default(),
        };
        let mut input = Composer::default();
        input.insert("Hello".chars());
        voice.press();
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(' '),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert!(voice.handle(&release, &mut input));
        voice.phase = Phase::Finishing;
        voice.transcript.update("check this first draft", false);
        voice.transcript.update("check this new draft", false);
        voice
            .transcript
            .update(&"words I never said ".repeat(100), false);
        assert_eq!(voice.preview(&input).unwrap().take(), "Hello check this");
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
    }

    #[test]
    #[ignore = "runs native inference on the upstream speech sample"]
    fn bundled_tiny_transcribes_speech() {
        let wav = include_bytes!(concat!(
            env!("OUT_DIR"),
            "/whisper.cpp-1.9.5/samples/jfk.wav"
        ));
        let start = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples: Vec<_> = wav[start..]
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.)
            .collect();
        let mut engine = Engine::load().unwrap();
        let mut transcript = Agreement::default();
        for end in [RATE * 4, RATE * 7, samples.len()] {
            let final_pass = end == samples.len();
            let started = Instant::now();
            let text = engine
                .decode(
                    &samples[speech_region(&samples[..end]).unwrap()],
                    &AtomicBool::new(false),
                )
                .unwrap();
            eprintln!("final={final_pass} {:?} {text}", started.elapsed());
            transcript.update(&text, final_pass);
        }
        let text = transcript.visible.to_lowercase();
        assert!(text.contains("country"), "{text}");
    }
}
