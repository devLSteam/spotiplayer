//! The sound output. Everything that plays writes into the same buffer, so
//! one track follows the other without a gap wherever they come from.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use spotiplayer_core::desk::Desk;
use spotiplayer_core::studio::Space;

use crate::beats::Beats;
use crate::deck::Deck;
use crate::equalizer::{limit, Equalizer, Gains};
use crate::mix::{Convert, Entry, Look, Mixer, Plan, BLOCK};
use crate::stretch::{Frame, Stretch};
use crate::studio::Room;
use crate::together::{self, Tap, DELAY_MS};
use crate::watch::{Listener, Watch};

/// Spotify's rate, which nearly every device takes.
const USUAL_RATE: u32 = 44_100;
/// How much waits to be played. More means fewer wake-ups for the processor;
/// skipping and seeking empty the buffer and so are not delayed by it.
const BUFFER_MS: usize = 500;
const PATIENCE: Duration = Duration::from_secs(5);

enum Order {
    Open,
    /// Lets go of the device, after the rest was played if `drain` is set.
    Close {
        drain: bool,
    },
}

pub struct Speaker {
    shared: Arc<Shared>,
    orders: Mutex<Sender<Order>>,
}

struct Shared {
    buffer: Mutex<Buffer>,
    /// Something was taken out of the buffer, or the device has changed.
    moved: Condvar,
    /// Silence at once, without losing what is buffered.
    held: AtomicBool,
    /// An `f32`, from 0 to 1.
    volume: AtomicU32,
    /// Listens for the tempo of the current track.
    beats: Mutex<Option<Beats>>,
    /// Sends the sound to other devices, too.
    tap: Mutex<Option<Tap>>,
    /// The next track is mixed into the end of this one. Taken before
    /// `buffer`, and never by the output.
    mixer: Mutex<Option<Mixer>>,
    watch: Arc<Watch>,
}

/// When the next track begins to be heard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Begins {
    /// Not clear yet. So much of the old track is left.
    Unknown(u32),
    In(u32, Entry),
}

/// One track goes over into the next.
struct Fade {
    /// Where the next sample of the new track belongs in the buffer.
    at: usize,
    /// Samples of the new track so far, and until it is as loud as usual.
    done: usize,
    length: usize,
}

impl Fade {
    /// How loud the old and the new track are. Together they are as loud as
    /// one alone.
    fn levels(&self) -> (f32, f32) {
        let part = self.done as f32 / self.length.max(1) as f32;
        let (new, old) = (part.min(1.0) * std::f32::consts::FRAC_PI_2).sin_cos();
        (old, new)
    }
}

#[derive(Default)]
struct Buffer {
    /// Stereo samples at the rate of the device.
    samples: VecDeque<f32>,
    /// 0 while there is no device.
    rate: u32,
    convert: Convert,
    stretch: Stretch,
    /// How much more waits, for the end of the track to be mixed with the
    /// start of the next one.
    ahead_ms: u32,
    /// The next samples belong to a new track that fades in.
    begins: bool,
    fade: Option<Fade>,
    /// Where the next sample of the track belongs that is mixed in.
    mix: Option<usize>,
    /// Where that track began, and how.
    starts: usize,
    entry: Entry,
    /// The old track from there on as it was, in case another one follows.
    old: Vec<f32>,
    /// Who still waits to write something from before the last change of
    /// this is too late.
    turn: u32,
    gains: Gains,
    reverb: f32,
    space: Space,
    desk: Desk,
}

impl Shared {
    fn buffer(&self) -> MutexGuard<'_, Buffer> {
        self.buffer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mixer(&self) -> MutexGuard<'_, Option<Mixer>> {
        self.mixer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tap(&self) -> MutexGuard<'_, Option<Tap>> {
        self.tap.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Speaker {
    pub fn new(watch: Arc<Watch>, on_error: impl Fn(String) + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            buffer: Mutex::default(),
            moved: Condvar::new(),
            held: AtomicBool::new(false),
            volume: AtomicU32::new(1f32.to_bits()),
            beats: Mutex::default(),
            tap: Mutex::default(),
            mixer: Mutex::default(),
            watch,
        });
        let (sender, orders) = channel();
        let (worker, again) = (shared.clone(), sender.clone());
        // Streams cannot move between threads everywhere, so they stay here.
        std::thread::Builder::new()
            .name("speaker".into())
            .spawn(move || run(&worker, &orders, &again, &on_error))
            .expect("cannot start the thread for sound");
        Self {
            shared,
            orders: Mutex::new(sender),
        }
    }

    fn order(&self, order: Order) {
        let orders = self.orders.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = orders.send(order);
    }

    pub fn set_volume(&self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        self.shared
            .volume
            .store(volume.to_bits(), Ordering::Relaxed);
    }

    /// Gets ready for [`Self::write`].
    pub fn open(&self) {
        self.shared.held.store(false, Ordering::Relaxed);
        self.order(Order::Open);
    }

    /// Silence right now. What is buffered plays after the next `open`.
    pub fn hold(&self) {
        self.shared.held.store(true, Ordering::Relaxed);
        self.quiet();
        self.shared.moved.notify_all();
        self.order(Order::Close { drain: false });
    }

    /// Ends after what is buffered.
    pub fn close(&self) {
        let drain = !self.shared.held.load(Ordering::Relaxed);
        self.order(Order::Close { drain });
    }

    /// Forgets what is buffered.
    pub fn clear(&self) {
        let mut mixer = self.shared.mixer();
        *mixer = None;
        let mut buffer = self.shared.buffer();
        buffer.samples.clear();
        buffer.stretch.clear();
        buffer.begins = false;
        buffer.fade = None;
        buffer.forget_mix();
        drop((buffer, mixer));
        self.quiet();
        self.shared.moved.notify_all();
    }

    fn quiet(&self) {
        if let Some(tap) = &mut *self.shared.tap() {
            tap.clear();
        }
    }

    /// Plays together with other devices, or alone again.
    pub fn set_tap(&self, tap: Option<Tap>) {
        *self.shared.tap() = tap;
    }

    /// How fast and how high it plays, both as factors, from now on.
    pub fn set_speed(&self, speed: f32, pitch: f32, music: bool) {
        self.shared.buffer().stretch.set(speed, pitch, music);
    }

    pub fn set_room(&self, reverb: f32, space: Space) {
        let mut buffer = self.shared.buffer();
        (buffer.reverb, buffer.space) = (reverb, space);
    }

    /// Keeps this much more of the sound, so that tracks can fade.
    pub fn set_ahead(&self, ms: u32) {
        self.shared.buffer().ahead_ms = ms;
    }

    /// What is written from now on is another track, which fades in while the
    /// rest of the last one fades out.
    pub fn fade(&self) {
        let mut buffer = self.shared.buffer();
        buffer.fade = None;
        buffer.begins = true;
    }

    /// What is written from now on is another track, which is mixed into the
    /// end of the last one.
    pub fn mix(&self, plan: Plan) {
        let mut mixer = self.shared.mixer();
        let mut buffer = self.shared.buffer();
        (buffer.begins, buffer.fade) = (false, None);
        buffer.forget_mix();
        *mixer = (buffer.rate > 0).then(|| Mixer::new(plan, buffer.rate));
    }

    /// The track that was to be mixed does not come. False if it was heard
    /// already.
    pub fn leave_mix(&self) -> bool {
        let mut mixer = self.shared.mixer();
        let mut buffer = self.shared.buffer();
        let decided = mixer.take().is_none_or(|mixer| mixer.is_decided());
        let starts = buffer.starts;
        let old = std::mem::take(&mut buffer.old);
        if decided && (starts == 0 || old.is_empty()) {
            return false;
        }
        if decided {
            buffer.samples.truncate(starts);
            buffer.samples.extend(old);
        }
        buffer.forget_mix();
        true
    }

    /// The new track is heard, so there is no way back.
    pub fn mix_begins(&self) {
        let old = std::mem::take(&mut self.shared.buffer().old);
        drop(old);
    }

    /// When the track after [`Self::mix`] can be heard, in time of the track.
    /// If the old one is nearly over, it goes on with what there is.
    pub fn begins(&self) -> Begins {
        let mut mixer = self.shared.mixer();
        if let Some(mixing) = mixer.as_mut().filter(|mixer| !mixer.is_decided()) {
            self.shared.go_on(mixing);
        }
        self.shared.end_mix(&mut mixer);
        let undecided = mixer.as_ref().is_some_and(|mixer| !mixer.is_decided());
        let buffer = self.shared.buffer();
        let ms = |samples: usize| {
            let frames = (samples / 2 + buffer.stretch.waiting()) as u64;
            (frames * 1000 / u64::from(buffer.rate.max(1))) as u32
        };
        match undecided {
            true => Begins::Unknown(ms(buffer.samples.len())),
            false => Begins::In(ms(buffer.starts), buffer.entry),
        }
    }

    pub fn set_gains(&self, gains: Gains) {
        self.shared.buffer().gains = gains;
    }

    pub fn set_desk(&self, desk: Desk) {
        self.shared.buffer().desk = desk;
    }

    fn beats(&self) -> MutexGuard<'_, Option<Beats>> {
        let beats = self.shared.beats.lock();
        beats.unwrap_or_else(PoisonError::into_inner)
    }

    /// Listens to what is written from now on, or not any more.
    pub fn listen(&self, listen: bool) {
        *self.beats() = listen.then(Beats::default);
    }

    /// The tempo, once enough was heard. Then there is no more listening.
    pub fn tempo(&self) -> Option<Option<f32>> {
        let beats = self.beats().take_if(|beats| beats.enough())?;
        Some(beats.bpm())
    }

    /// How far the sound is behind, in time of the track.
    pub fn buffered_ms(&self) -> u32 {
        let late = match &*self.shared.tap() {
            Some(_) => DELAY_MS,
            None => 0,
        };
        let buffer = self.shared.buffer();
        let frames = (buffer.waiting() / 2 + buffer.stretch.waiting()) as u64;
        late + (frames * 1000 / u64::from(buffer.rate.max(1))) as u32
    }

    /// Adds stereo samples and waits while the buffer is full. False without
    /// a device.
    pub fn write(&self, samples: &[f32], rate: u32) -> bool {
        if let Some(beats) = &mut *self.beats() {
            beats.push(samples, rate);
        }
        let turn = self.shared.buffer().turn;
        // Held back until it is clear where it belongs.
        let mut mixer = self.shared.mixer();
        if let Some(mixing) = mixer.as_mut().filter(|mixer| !mixer.is_decided()) {
            let to = mixing.rate;
            let mut convert = std::mem::take(&mut mixing.convert);
            convert.run(samples, rate, to, |samples| mixing.push(samples));
            mixing.convert = convert;
            if self.shared.buffer().rate == to {
                self.shared.go_on(mixing);
                self.shared.end_mix(&mut mixer);
                return true;
            }
            // Another device.
            *mixer = None;
        }
        drop(mixer);
        let mut buffer = self.shared.buffer();
        // During a pause nothing leaves the buffer, and whoever writes has to
        // get around to pausing, too.
        while !(self.shared.held.load(Ordering::Relaxed) && buffer.rate > 0) {
            // Fills up again from here, to sleep longer in between.
            if buffer.rate > 0 && buffer.waiting() <= buffer.low() + samples.len() {
                break;
            }
            let full = buffer.low() + buffer.rate as usize * BUFFER_MS / 1000;
            if buffer.rate > 0 && buffer.waiting() + samples.len() <= full {
                break;
            }
            let (next, waited) = self
                .shared
                .moved
                .wait_timeout(buffer, PATIENCE)
                .unwrap_or_else(PoisonError::into_inner);
            buffer = next;
            if waited.timed_out() {
                return false;
            }
        }
        drop(buffer);
        let mut mixer = self.shared.mixer();
        let mut buffer = self.shared.buffer();
        if buffer.turn != turn {
            return true;
        }
        match &mut *mixer {
            Some(mixing) if mixing.rate == buffer.rate => {
                drop(buffer);
                let to = mixing.rate;
                let mut convert = std::mem::take(&mut mixing.convert);
                convert.run(samples, rate, to, |samples| mixing.push(samples));
                mixing.convert = convert;
                self.shared.go_on(mixing);
                self.shared.end_mix(&mut mixer);
            }
            _ => {
                *mixer = None;
                buffer.push(samples, rate);
            }
        }
        true
    }
}

impl Shared {
    /// Decides how the tracks go together as soon as that is possible, and
    /// mixes what is there of the new one. The output never waits for more
    /// than a small part of it.
    fn go_on(&self, mixer: &mut Mixer) {
        if !mixer.is_decided() {
            let left = self.buffer().samples.len() / 2;
            if !mixer.is_ready(left) {
                return;
            }
            self.decide(mixer);
        }
        let mut block = Vec::with_capacity(BLOCK);
        loop {
            mixer.next(&mut block);
            if block.is_empty() {
                return;
            }
            let mut buffer = self.buffer();
            let Some(mut at) = buffer.mix else { return };
            for mixed in block.drain(..) {
                let old = buffer.samples.get(at + 1);
                let old = old.map(|right| (buffer.samples[at], *right));
                let (left, right) = mixer.blend(old, mixed);
                match old {
                    Some(_) => (buffer.samples[at], buffer.samples[at + 1]) = (left, right),
                    None => buffer.samples.extend([left, right]),
                }
                at += 2;
            }
            buffer.mix = Some(at);
        }
    }

    /// The last samples in short parts, as the output has to get at them, too.
    /// Counted from the end, as it takes from the start.
    fn read_end(&self, mut count: usize, mut take: impl FnMut(&[f32])) {
        let mut part = Vec::with_capacity(BLOCK * 2);
        while count > 0 {
            let buffer = self.buffer();
            let length = buffer.samples.len();
            let start = length.saturating_sub(count);
            let end = (start + BLOCK * 2).min(length);
            part.clear();
            part.extend(buffer.samples.range(start..end));
            drop(buffer);
            take(&part);
            count = count.saturating_sub(BLOCK * 2);
        }
    }

    fn decide(&self, mixer: &mut Mixer) {
        let mut look = Look::new(mixer.rate);
        let length = self.buffer().samples.len();
        self.read_end(length, |part| look.push(part));
        let left = self.buffer().samples.len() / 2;
        let (cue, entry) = mixer.decide(&look, left);
        let mut old = Vec::with_capacity(cue.start * 2);
        self.read_end(cue.start * 2, |part| old.extend_from_slice(part));
        let mut buffer = self.buffer();
        let length = buffer.samples.len();
        let start = length.saturating_sub(cue.start * 2);
        let end = length.saturating_sub(cue.end * 2).max(start);
        buffer.samples.truncate(end);
        (buffer.mix, buffer.starts, buffer.entry) = (Some(start), start, entry);
        buffer.old = old;
        drop(buffer);
        if let Some(beat) = cue.echo.filter(|beat| *beat > 0) {
            self.echo(beat, (end - start) / 2);
        }
    }

    /// Ends the old track where the new one begins, but for its echo.
    fn echo(&self, beat: usize, length: usize) {
        const SOFTER: f32 = 0.5;
        // As long as it takes to end without a click.
        const END: usize = 200;
        let mut done = 0;
        while done < length {
            let mut buffer = self.buffer();
            let first = buffer.samples.len().saturating_sub((length - done) * 2);
            for frame in 0..BLOCK.min(length - done) {
                let old = 1.0 - ((done + frame) as f32 / END as f32).min(1.0);
                for at in [first + frame * 2, first + frame * 2 + 1] {
                    let before = at.checked_sub(beat * 2);
                    let before = before.map_or(0.0, |at| buffer.samples[at]);
                    let sample = &mut buffer.samples[at];
                    *sample = *sample * old + before * SOFTER * (1.0 - old);
                }
            }
            done += BLOCK.min(length - done);
        }
    }

    /// Goes on as usual once only the new track is left.
    fn end_mix(&self, mixer: &mut Option<Mixer>) {
        let Some(rest) = mixer.as_mut().and_then(Mixer::finish) else {
            return;
        };
        let mut buffer = self.buffer();
        if let Some(at) = buffer.mix.take() {
            buffer.samples.truncate(at);
        }
        let samples = rest.into_iter().flat_map(|(left, right)| [left, right]);
        buffer.samples.extend(samples);
        buffer.convert = mixer.take().map(|mixer| mixer.convert).unwrap_or_default();
    }
}

impl Buffer {
    fn forget_mix(&mut self) {
        (self.mix, self.starts, self.entry) = Default::default();
        self.old = Vec::new();
        self.turn += 1;
    }

    /// Samples of the current track that were not heard yet.
    fn waiting(&self) -> usize {
        match (self.mix, &self.fade) {
            (Some(at), _) => at,
            (_, Some(fade)) => fade.at,
            _ if self.begins => 0,
            _ => self.samples.len(),
        }
    }

    /// Below this it is time for more: half of the usual, and what waits for
    /// the next track.
    fn low(&self) -> usize {
        let usual = self.rate as usize * BUFFER_MS / 1000;
        usual + self.rate as usize * 2 * self.ahead_ms as usize / 1000
    }

    fn put(&mut self, samples: &[f32]) {
        if std::mem::take(&mut self.begins) {
            let length = self.rate as usize * self.ahead_ms as usize / 1000 * 2;
            let length = length.min(self.samples.len() / 2 * 2);
            self.fade = (length > 0).then(|| Fade {
                at: self.samples.len() - length,
                done: 0,
                length,
            });
        }
        let Some(mut fade) = self.fade.take() else {
            self.samples.extend(samples);
            return;
        };
        for sample in samples {
            let (old, new) = fade.levels();
            match self.samples.get_mut(fade.at) {
                Some(mixed) => *mixed = *mixed * old + sample * new,
                None => self.samples.push_back(sample * new),
            }
            fade.at += 1;
            fade.done += 1;
        }
        if fade.done < fade.length || fade.at < self.samples.len() {
            self.fade = Some(fade);
        }
    }

    fn take(&mut self) -> Option<Frame> {
        if self.samples.len() < 2 {
            return None;
        }
        let mut next = || self.samples.pop_front().unwrap_or(0.0);
        let frame = (next(), next());
        if let Some(fade) = &mut self.fade {
            fade.at = fade.at.saturating_sub(2);
        }
        if let Some(at) = &mut self.mix {
            *at = at.saturating_sub(2);
        }
        self.starts = self.starts.saturating_sub(2);
        Some(frame)
    }

    fn push(&mut self, samples: &[f32], rate: u32) {
        let mut convert = std::mem::take(&mut self.convert);
        convert.run(samples, rate, self.rate, |samples| self.put(samples));
        self.convert = convert;
    }
}

/// Plays until it is dropped.
type Stream = Box<dyn std::any::Any>;

fn run(
    shared: &Arc<Shared>,
    orders: &Receiver<Order>,
    again: &Sender<Order>,
    on_error: &dyn Fn(String),
) {
    let mut stream: Option<Stream> = None;
    let mut draining = false;
    let lost = Arc::new(AtomicBool::new(false));
    loop {
        let order = if draining {
            orders.recv_timeout(Duration::from_millis(20))
        } else {
            orders.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match order {
            Ok(Order::Open) => {
                draining = false;
                if lost.swap(false, Ordering::Relaxed) {
                    stream = None;
                }
                if stream.is_none() {
                    match open(shared, &lost, again) {
                        Ok(started) => stream = Some(started),
                        Err(e) => {
                            log::warn!("no sound output: {e}");
                            on_error(format!("No sound output: {e}"));
                        }
                    }
                }
            }
            Ok(Order::Close { drain }) => {
                draining = drain && stream.is_some();
                if !draining {
                    stream = None;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let rings = shared.tap().as_ref().is_some_and(Tap::rings);
                let buffer = shared.buffer();
                let through = buffer.samples.is_empty() && buffer.stretch.waiting() == 0;
                drop(buffer);
                if through && !rings {
                    draining = false;
                    stream = None;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(not(test))]
fn open(
    shared: &Arc<Shared>,
    lost: &Arc<AtomicBool>,
    again: &Sender<Order>,
) -> Result<Stream, String> {
    Ok(Box::new(start(shared, lost, again)?))
}

/// Takes the sound as a device would, and keeps it.
#[cfg(test)]
fn open(shared: &Arc<Shared>, _: &Arc<AtomicBool>, _: &Sender<Order>) -> Result<Stream, String> {
    const RATE: u32 = 44_100;
    struct Playing(Arc<AtomicBool>);
    impl Drop for Playing {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Relaxed);
        }
    }
    set_rate(&mut shared.buffer(), RATE);
    let playing = Arc::new(AtomicBool::new(true));
    let (shared, plays) = (shared.clone(), playing.clone());
    std::thread::spawn(move || {
        let begin = Instant::now();
        let mut frames = 0;
        while plays.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
            let due = (begin.elapsed().as_secs_f64() * f64::from(RATE)) as usize;
            if !shared.held.load(Ordering::Relaxed) {
                let mut buffer = shared.buffer();
                let mut stretch = std::mem::take(&mut buffer.stretch);
                let mut heard = tests::HEARD.lock().unwrap();
                let heard = heard.entry(Arc::as_ptr(&shared) as usize).or_default();
                heard.extend((frames..due).map(|_| {
                    let frame = stretch.next(&mut || buffer.take());
                    frame.unwrap_or_default().0
                }));
                buffer.stretch = stretch;
            }
            frames = due;
            shared.moved.notify_all();
        }
    });
    Ok(Box::new(Playing(playing)))
}

fn set_rate(buffer: &mut Buffer, rate: u32) {
    if buffer.rate == rate {
        return;
    }
    let mut stretch = std::mem::take(&mut buffer.stretch);
    stretch.set_rate(rate);
    *buffer = Buffer {
        rate,
        stretch,
        ahead_ms: buffer.ahead_ms,
        gains: buffer.gains,
        reverb: buffer.reverb,
        space: std::mem::take(&mut buffer.space),
        desk: buffer.desk,
        turn: buffer.turn,
        ..Default::default()
    };
}

#[cfg_attr(test, allow(dead_code))]
fn start(
    shared: &Arc<Shared>,
    lost: &Arc<AtomicBool>,
    again: &Sender<Order>,
) -> Result<cpal::Stream, String> {
    let (device, config) = usual_device()?;
    let rate = config.sample_rate().0;
    set_rate(&mut shared.buffer(), rate);
    shared.moved.notify_all();
    let context = (shared.clone(), lost.clone(), again.clone());
    let stream = match config.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, &config.config(), context),
        SampleFormat::I16 => build::<i16>(&device, &config.config(), context),
        SampleFormat::I32 => build::<i32>(&device, &config.config(), context),
        SampleFormat::U8 => build::<u8>(&device, &config.config(), context),
        other => return Err(format!("unknown format {other}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

/// The device sound comes from, and how it wants it.
pub(crate) fn usual_device() -> Result<(cpal::Device, cpal::SupportedStreamConfig), String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("there is no device")?;
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    let usual = device
        .supported_output_configs()
        .map_err(|e| e.to_string())?
        .filter(|c| c.channels() == 2)
        .filter(|c| matches!(c.sample_format(), SampleFormat::F32 | SampleFormat::I16))
        .filter_map(|c| c.try_with_sample_rate(cpal::SampleRate(USUAL_RATE)))
        .max_by_key(|c| c.sample_format() == SampleFormat::F32);
    Ok((device, usual.unwrap_or(default)))
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    (shared, lost, again): (Arc<Shared>, Arc<AtomicBool>, Sender<Order>),
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels);
    let rate = config.sample_rate.0;
    let mut equalizer = Equalizer::default();
    let mut room = Room::default();
    // Only while somebody uses it.
    let mut deck: Option<Deck> = None;
    let mut listener = Listener::default();
    let mut volume = f32::from_bits(shared.volume.load(Ordering::Relaxed));
    let play = move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
        let frames_wanted = out.len() / channels;
        let held = shared.held.load(Ordering::Relaxed);
        let wanted = f32::from_bits(shared.volume.load(Ordering::Relaxed));
        let mut buffer = shared.buffer();
        equalizer.set(buffer.gains, rate);
        let mut stretch = std::mem::take(&mut buffer.stretch);
        let (reverb, space) = (buffer.reverb, std::mem::take(&mut buffer.space));
        let desk = buffer.desk;
        let wanted_deck = desk.armed || desk.is_on();
        if wanted_deck && deck.is_none() {
            deck = Some(Deck::new(rate));
        } else if !wanted_deck && deck.as_ref().is_some_and(Deck::is_idle) {
            deck = None;
        }
        let next = || {
            if held {
                return None;
            }
            let frame = stretch.next(&mut || buffer.take());
            // An echo goes on without the music.
            let rings = deck.as_ref().is_some_and(Deck::rings);
            let mut frame = frame.or(rings.then_some((0.0, 0.0)))?;
            if let Some(deck) = &mut deck {
                frame = limit(deck.run(frame, &desk));
            }
            Some(room.run(equalizer.run(frame), reverb, &space, rate))
        };
        let mut frames = out.chunks_mut(channels);
        let watched = shared.watch.is_on() && !held;
        let (now, latency) = (Instant::now(), together::latency(info));
        let mut count = 0;
        let mut put = |(left, right): Frame| {
            if watched {
                let at = || now + latency + Duration::from_secs_f32(count as f32 / rate as f32);
                listener.hear((left, right), rate, &shared.watch, at);
                count += 1;
            }
            // Changes at once would crackle.
            volume += (wanted - volume) * 0.002;
            let (left, right) = (left * volume, right * volume);
            for (channel, sample) in frames.next().into_iter().flatten().enumerate() {
                *sample = T::from_sample(match (channels, channel) {
                    (1, _) => (left + right) / 2.0,
                    (_, 0) => left,
                    (_, 1) => right,
                    _ => 0.0,
                });
            }
        };
        match &mut *shared.tap() {
            Some(tap) => tap.run(latency, frames_wanted, rate, next, put),
            None => {
                let mut next = next;
                (0..frames_wanted).for_each(|_| put(next().unwrap_or_default()));
            }
        }
        (buffer.stretch, buffer.space) = (stretch, space);
        shared.watch.set_place(room.place());
        let low = buffer.waiting() <= buffer.low();
        drop(buffer);
        if low {
            shared.moved.notify_all();
        }
    };
    let failed = move |e: cpal::StreamError| {
        // Phones end the stream when headphones come or go. A new one plays
        // on the new device.
        log::info!("the sound output changed: {e}");
        if matches!(e, cpal::StreamError::DeviceNotAvailable) && !lost.swap(true, Ordering::Relaxed)
        {
            let _ = again.send(Order::Open);
        }
    };
    device
        .build_output_stream(config, play, failed, None)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::beats::tests::song;
    use crate::mix::{choose, Kind, Song, Transition};

    /// What each speaker has played, on the left.
    pub static HEARD: Mutex<BTreeMap<usize, Vec<f32>>> = Mutex::new(BTreeMap::new());

    impl Speaker {
        pub fn heard(&self) -> Vec<f32> {
            let heard = HEARD.lock().unwrap();
            let heard = heard.get(&(Arc::as_ptr(&self.shared) as usize));
            heard.cloned().unwrap_or_default()
        }
    }

    #[test]
    fn converts_the_rate() {
        let mut buffer = Buffer {
            rate: 48_000,
            ..Default::default()
        };
        let second: Vec<f32> = (0..88_200).map(|_| 0.5).collect();
        // In parts, as it arrives.
        second
            .chunks(1000)
            .for_each(|part| buffer.push(part, 44_100));
        assert!(buffer.samples.len().abs_diff(96_000) <= 4);
        assert!(buffer
            .samples
            .iter()
            .skip(4)
            .all(|s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn mixes_the_end_with_the_start() {
        let mut buffer = Buffer {
            rate: 1000,
            ahead_ms: 1000,
            ..Default::default()
        };
        buffer.push(&[0.5; 3000], 1000);
        assert_eq!(buffer.waiting(), 3000);
        buffer.begins = true;
        // Nothing of the new track is there yet.
        assert_eq!(buffer.waiting(), 0);
        buffer.push(&[0.5; 1000], 1000);
        assert_eq!((buffer.samples.len(), buffer.waiting()), (3000, 2000));
        // Heard in the meantime.
        (0..100).for_each(|_| _ = buffer.take());
        assert_eq!(buffer.waiting(), 1800);
        buffer.push(&[0.5; 1500], 1000);
        assert!(buffer.fade.is_none());
        assert_eq!((buffer.samples.len(), buffer.waiting()), (3300, 3300));
        let sound: Vec<f32> = buffer.samples.into();
        // Before, in the middle and after.
        assert_eq!(sound[700], 0.5);
        assert!((sound[1800] - 0.5 * 2f32.sqrt()).abs() < 0.01);
        assert!((sound[3000] - 0.5).abs() < 1e-3);
        assert!(sound.iter().all(|s| (0.49..0.72).contains(s)));
    }

    #[test]
    fn fades_even_if_the_next_track_is_late() {
        let mut buffer = Buffer {
            rate: 1000,
            ahead_ms: 1000,
            ..Default::default()
        };
        buffer.push(&[0.5; 400], 1000);
        buffer.begins = true;
        (0..150).for_each(|_| _ = buffer.take());
        buffer.push(&[0.5; 1000], 1000);
        assert_eq!(buffer.samples.len(), 1000);
        assert!(buffer.fade.is_none());
    }

    const RATE: u32 = 44_100;

    /// Clicks of this height at this tempo, with some silence before and after.
    fn clicks(bpm: f32, hertz: f32, seconds: f32, silence: f32) -> Vec<f32> {
        let frames = |seconds: f32| (seconds * RATE as f32) as usize;
        let mut samples = vec![0.0; frames(silence) * 2];
        samples.extend((0..frames(seconds)).flat_map(|frame| {
            let time = frame as f32 / RATE as f32;
            let since = (time * bpm / 60.0).fract() * 60.0 / bpm;
            [(time * hertz * std::f32::consts::TAU).sin() * (-since * 60.0).exp() * 0.8; 2]
        }));
        samples.extend(vec![0.0; frames(silence) * 2]);
        samples
    }

    fn mixed(kind: Kind, bpm: (f32, f32), a: &[f32], b: &[f32]) -> (Vec<f32>, usize, Entry) {
        let song = |bpm| Song {
            bpm,
            ..Default::default()
        };
        let transition = Transition { kind, bars: 0 };
        let plan = choose(transition, &song(bpm.0), &song(bpm.1), false);
        let speaker = Speaker::new(Arc::default(), |_| {});
        set_rate(&mut speaker.shared.buffer(), RATE);
        speaker.set_ahead(100_000);
        // As it is when the old track ends.
        let kept = plan.ahead_ms() as usize * RATE as usize / 1000 * 2;
        let a = &a[a.len().saturating_sub(kept)..];
        a.chunks(2048)
            .for_each(|part| _ = speaker.write(part, RATE));
        speaker.mix(plan);
        assert!(matches!(speaker.begins(), Begins::Unknown(1..)));
        b.chunks(2048)
            .for_each(|part| _ = speaker.write(part, RATE));
        let mut buffer = speaker.shared.buffer();
        assert!(buffer.mix.is_none(), "the mix is not over");
        assert_eq!(buffer.waiting(), buffer.samples.len());
        let sound = std::mem::take(&mut buffer.samples).into();
        (sound, buffer.starts, buffer.entry)
    }

    /// When the clicks of this height begin, in milliseconds.
    fn onsets(sound: &[f32], hertz: f32) -> Vec<f32> {
        let step = RATE as usize / 1000;
        let ms = |n: usize| (n * step) as f32 * 1000.0 / RATE as f32;
        let levels: Vec<f32> = sound
            .chunks(step * 2)
            .enumerate()
            .map(|(block, part)| {
                let (mut x, mut y) = (0.0, 0.0);
                for (n, frame) in part.chunks(2).enumerate() {
                    let time = (block * step + n) as f32 / RATE as f32;
                    let (sin, cos) = (time * hertz * std::f32::consts::TAU).sin_cos();
                    (x, y) = (x + frame[0] * cos, y + frame[0] * sin);
                }
                x.hypot(y) / step as f32
            })
            .collect();
        (3..levels.len() - 3)
            .filter(|n| levels[*n] > 0.02)
            .filter(|n| levels[*n] > 2.0 * levels[n - 2] && levels[n + 1] >= levels[*n] * 0.8)
            .fold(Vec::new(), |mut found, n| {
                if found.last().is_none_or(|last| ms(n) - last > 150.0) {
                    found.push(ms(n));
                }
                found
            })
    }

    #[test]
    fn beats_meet_in_the_mix() {
        for (a, b) in [
            (120.0, 124.0),
            (120.0, 120.5),
            (128.0, 119.0),
            (87.0, 172.0),
            (140.0, 72.0),
            (100.0, 100.0),
        ] {
            // Spotify's tempos are rounded, and some are not known at all.
            for known in [(a + 0.2, b - 0.2), (0.0, 0.0)] {
                if known.0 == 0.0 && (a / b > 1.5 || b / a > 1.5) {
                    continue;
                }
                let name = format!("{a} {b} {known:?}");
                let old = clicks(a, 1000.0, 40.0, 1.3);
                let new = clicks(b, 3000.0, 40.0, 0.7);
                let (sound, start, entry) = mixed(Kind::Auto, known, &old, &new);
                assert!(entry.length_ms > 5000, "{name}: {entry:?}");
                assert!((500..750).contains(&entry.skip_ms), "{name}: {entry:?}");
                let start = start as f32 / 2.0 * 1000.0 / RATE as f32;
                let (first, second) = (onsets(&sound, 1000.0), onsets(&sound, 3000.0));
                let beat = 60_000.0 / a.max(b);
                let mut count = 0;
                let mut most = 0f32;
                let end = first.last().unwrap() + 10.0;
                for at in second.iter().filter(|at| (start..end).contains(*at)) {
                    let off = first.iter().map(|other| (at - other) / beat);
                    let off = off.map(|off| (off - off.round()) * beat);
                    let off = off.min_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap();
                    most = most.max(off.abs());
                    count += 1;
                }
                println!("{name}: {most} ms at most in {count} beats, {entry:?}");
                assert!(count >= 6, "{name}: {count}");
                assert!(most < 15.0, "{name}: {most}");
                // Its own tempo again afterwards.
                let after = &second[second.len() - 8..];
                let own = (after[7] - after[0]) / 7.0;
                assert!((own - 60_000.0 / b).abs() < 0.5, "{name}: {own}");
                assert!(sound.iter().all(|s| s.abs() <= 1.0));
            }
        }
    }

    fn loudness(sound: &[f32]) -> Vec<f32> {
        let (parts, _) = sound.as_chunks::<{ RATE as usize * 2 }>();
        parts
            .iter()
            .map(|part| (part.iter().map(|s| s * s).sum::<f32>() / part.len() as f32).sqrt())
            .collect()
    }

    #[test]
    fn stays_as_loud_as_it_was() {
        let old = song(120.0, 40.0, RATE);
        let new = song(123.0, 40.0, RATE);
        for kind in [
            Kind::Auto,
            Kind::Fade,
            Kind::Rise,
            Kind::Echo,
            Kind::Cut,
            Kind::None,
        ] {
            let (sound, start, entry) = mixed(kind, (120.0, 123.0), &old, &new);
            let usual = loudness(&new);
            let usual = usual.iter().sum::<f32>() / usual.len() as f32;
            let levels = loudness(&sound);
            let range = levels.iter().fold((f32::MAX, 0f32), |(low, high), level| {
                (low.min(*level / usual), high.max(*level / usual))
            });
            println!("{kind:?}: {range:?} at {start}, {entry:?}");
            // Within 3 dB.
            assert!(range.0 > 0.7 && range.1 < 1.42, "{kind:?}: {levels:?}");
            assert!(sound.iter().all(|s| s.abs() <= 1.0));
            // Nothing is lost of songs that stay as they are.
            if kind == Kind::None {
                assert_eq!(&sound[start..], &new[..]);
                assert_eq!(&sound[..start], &old[old.len() - start..]);
            }
        }
    }

    #[test]
    fn songs_without_a_beat_fade() {
        let old: Vec<f32> = (0..RATE * 30)
            .flat_map(|n| [(n as f32 * 0.05).sin() * 0.3; 2])
            .collect();
        let new = clicks(120.0, 1000.0, 30.0, 0.0);
        let (_, _, entry) = mixed(Kind::Auto, (120.0, 120.0), &old, &new);
        assert_eq!((entry.shift_ms, entry.length_ms), (0, 5000));
    }

    #[test]
    fn goes_back_if_something_else_follows() {
        let speaker = Speaker::new(Arc::default(), |_| {});
        set_rate(&mut speaker.shared.buffer(), RATE);
        speaker.set_ahead(100_000);
        let old = clicks(120.0, 1000.0, 20.0, 0.5);
        speaker.write(&old, RATE);
        let plan = choose(
            Transition::default(),
            &Song::default(),
            &Song::default(),
            false,
        );
        speaker.mix(plan);
        let new = clicks(120.0, 3000.0, 30.0, 0.0);
        new.chunks(2048)
            .for_each(|part| _ = speaker.write(part, RATE));
        assert!(matches!(speaker.begins(), Begins::In(1.., _)));
        assert!(speaker.leave_mix());
        let samples: Vec<f32> = speaker.shared.buffer().samples.iter().copied().collect();
        assert!(samples == old);
        assert_eq!(speaker.shared.buffer().starts, 0);
    }

    /// Without a device, but in real time.
    #[test]
    fn has_no_gap() {
        let speaker = Speaker::new(Arc::default(), |_| {});
        let plan = choose(
            Transition::default(),
            &Song::default(),
            &Song::default(),
            true,
        );
        speaker.set_ahead(plan.ahead_ms());
        speaker.open();
        let sound = |range: std::ops::Range<usize>| -> Vec<f32> {
            range
                .flat_map(|n| [(n as f32 * 0.05).sin() * 0.5; 2])
                .collect()
        };
        let half = RATE as usize * 2;
        let write = |sound: Vec<f32>| {
            for part in sound.chunks(2048) {
                assert!(speaker.write(part, RATE));
            }
        };
        write(sound(0..half));
        speaker.mix(plan);
        write(sound(half..half * 3 / 2));
        std::thread::sleep(Duration::from_millis(3500));
        let heard = speaker.heard();
        let wanted = sound(0..half * 3 / 2);
        let first = heard.iter().position(|s| *s != 0.0).unwrap() - 1;
        let same = heard[first..].iter().zip(wanted.iter().step_by(2));
        assert_eq!(same.filter(|(a, b)| a != b).count(), 0);
        assert!(heard.len() - first >= half * 3 / 2);
    }
}
