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
        let shown = together::shown_latency(info);
        shared.watch.set_latency(shown);
        let mut count = 0;
        let mut put = |(left, right): Frame| {
            if watched {
                let at = || now + shown + Duration::from_secs_f32(count as f32 / rate as f32);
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
pub(crate) mod tests;
