//! What the sound does right now, for the eyes and the fingers. It is measured
//! where the sound leaves, and handed out when it is heard.

use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::stretch::Frame;

/// How often it is looked at, in seconds.
const LOOK: f32 = 0.01;
const BANDS: usize = 3;
/// The bass carries the beat.
const WEIGHTS: [f32; BANDS] = [3.0, 1.0, 0.6];
/// No song has more than 250 beats a minute.
const APART: usize = 24;
/// Motors take a moment to be felt.
const MOTOR: Duration = Duration::from_millis(25);
/// More is not kept when nobody asks.
const MOST: usize = 200;
/// Values of the sound wave from one look, and as many as are handed out.
const PART: usize = 32;
pub const WAVE: usize = 4 * PART;

/// How loud it is for this song, each from 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Levels {
    pub bass: f32,
    pub middle: f32,
    pub treble: f32,
}

#[derive(Default)]
pub struct Watch {
    /// When somebody looked last, in milliseconds since `start`.
    looked: AtomicU64,
    start: OnceLock<Instant>,
    /// Where the sound is around the head: two `f32`.
    place: AtomicU64,
    /// How long the sound takes from here to the ear, in milliseconds.
    latency: AtomicU64,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    levels: VecDeque<(Instant, Levels, [f32; PART])>,
    /// The wave as far as it was heard, the newest last.
    wave: VecDeque<f32>,
    beats: VecDeque<(Instant, f32)>,
}

impl Watch {
    /// From 1, as 0 is never.
    fn time(&self) -> u64 {
        self.start.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
    }

    fn looks(&self) {
        self.looked.store(self.time(), Ordering::Relaxed);
    }

    /// Measuring costs a little, so only while someone looks.
    pub(crate) fn is_on(&self) -> bool {
        let looked = self.looked.load(Ordering::Relaxed);
        looked > 0 && self.time().saturating_sub(looked) < 1000
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The loudest since the last time, or `None` if there is nothing new.
    pub fn levels(&self) -> Option<Levels> {
        self.looks();
        let now = Instant::now();
        let mut seen = self.seen();
        let mut most: Option<Levels> = None;
        while let Some((_, levels, wave)) = seen.levels.pop_front_if(|(at, ..)| *at <= now) {
            seen.wave.extend(wave);
            let old = seen.wave.len().saturating_sub(WAVE);
            seen.wave.drain(..old);
            let before = most.unwrap_or_default();
            most = Some(Levels {
                bass: before.bass.max(levels.bass),
                middle: before.middle.max(levels.middle),
                treble: before.treble.max(levels.treble),
            });
        }
        most
    }

    /// The wave that was heard up to the last look at the levels, each value
    /// from -1 to 1.
    pub fn wave(&self) -> [f32; WAVE] {
        let seen = self.seen();
        let mut wave = [0.0; WAVE];
        for (value, heard) in wave.iter_mut().zip(&seen.wave) {
            *value = *heard;
        }
        wave
    }

    /// How strong the beat is that has to be felt now.
    pub fn beat(&self) -> Option<f32> {
        self.looks();
        let now = Instant::now() + MOTOR;
        let mut seen = self.seen();
        let mut last = None;
        while let Some((at, strength)) = seen.beats.pop_front_if(|(at, _)| *at <= now) {
            // Late ones would only confuse.
            last = (now - at < Duration::from_millis(80)).then_some(strength);
        }
        last
    }

    /// To the right and to the back, each from -1 to 1.
    pub fn place(&self) -> (f32, f32) {
        let bits = self.place.load(Ordering::Relaxed);
        (
            f32::from_bits((bits >> 32) as u32),
            f32::from_bits(bits as u32),
        )
    }

    /// How much later than the player says it is heard.
    pub fn latency(&self) -> Duration {
        Duration::from_millis(self.latency.load(Ordering::Relaxed))
    }

    pub(crate) fn set_latency(&self, latency: Duration) {
        self.latency
            .store(latency.as_millis() as u64, Ordering::Relaxed);
    }

    pub(crate) fn set_place(&self, (x, y): (f32, f32)) {
        let bits = u64::from(x.to_bits()) << 32 | u64::from(y.to_bits());
        self.place.store(bits, Ordering::Relaxed);
    }

    fn put(&self, at: Instant, levels: Levels, wave: [f32; PART], beat: Option<f32>) {
        let mut seen = self.seen();
        if seen.levels.len() >= MOST {
            seen.levels.pop_front();
        }
        seen.levels.push_back((at, levels, wave));
        if let Some(strength) = beat {
            if seen.beats.len() >= MOST {
                seen.beats.pop_front();
            }
            seen.beats.push_back((at, strength));
        }
    }
}

/// Listens to what leaves.
#[derive(Default)]
pub(crate) struct Listener {
    low: f32,
    middle: f32,
    energy: [f32; BANDS],
    frames: f32,
    /// As loud as it was lately, to see quiet songs as well.
    most: [f32; BANDS],
    before: [f32; BANDS],
    /// How much louder it got at each look.
    rises: VecDeque<f32>,
    /// Looks since the last beat.
    since: usize,
    wave: [f32; PART],
    /// The furthest the wave went lately.
    high: f32,
}

impl Listener {
    /// `at` is when this frame will be heard.
    pub fn hear(&mut self, frame: Frame, rate: u32, watch: &Watch, at: impl Fn() -> Instant) {
        let smooth = |hertz: f32| TAU * hertz / (rate as f32 + TAU * hertz);
        let sample = (frame.0 + frame.1) * 0.5;
        self.low += (sample - self.low) * smooth(140.0);
        self.middle += (sample - self.middle) * smooth(2500.0);
        let bands = [self.low, self.middle - self.low, sample - self.middle];
        for (energy, band) in self.energy.iter_mut().zip(bands) {
            *energy += band * band;
        }
        let step = rate as f32 * LOOK;
        let place = (self.frames / step * PART as f32) as usize;
        self.wave[place.min(PART - 1)] = self.middle;
        self.high = self.high.max(self.middle.abs()).max(0.02);
        self.frames += 1.0;
        if self.frames >= step {
            self.frames -= step;
            let (levels, beat) = self.look(step);
            let wave = self.wave.map(|value| value / self.high);
            self.high *= 0.998;
            watch.put(at(), levels, wave, beat);
        }
    }

    fn look(&mut self, step: f32) -> (Levels, Option<f32>) {
        let mut levels = [0.0; BANDS];
        let mut rise = 0.0;
        for band in 0..BANDS {
            let energy = std::mem::take(&mut self.energy[band]) / step;
            let loud = energy.sqrt();
            // Forgets loud places within some seconds. Silence stays silence.
            self.most[band] = loud.max(self.most[band] * 0.998).max(0.004);
            levels[band] = (loud / self.most[band]).powf(1.5);
            let ear = (energy * 1e4 + 1.0).ln();
            rise += (ear - self.before[band]).max(0.0) * WEIGHTS[band];
            self.before[band] = ear;
        }
        let beat = self.beat(rise);
        let [bass, middle, treble] = levels;
        (
            Levels {
                bass,
                middle,
                treble,
            },
            beat,
        )
    }

    /// It is a beat if it gets much louder than usual, all at once.
    fn beat(&mut self, rise: f32) -> Option<f32> {
        let count = self.rises.len().max(1) as f32;
        let mean = self.rises.iter().sum::<f32>() / count;
        let most = self.rises.iter().copied().fold(0.0, f32::max);
        if self.rises.len() >= MOST {
            self.rises.pop_front();
        }
        self.rises.push_back(rise);
        self.since += 1;
        let enough = (mean * 2.5).max(most * 0.45).max(0.5);
        if self.rises.len() < 20 || self.since < APART || rise < enough {
            return None;
        }
        self.since = 0;
        Some((rise / most.max(rise)).clamp(0.3, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feels_every_beat_and_nothing_else() {
        const RATE: u32 = 44_100;
        let watch = Watch::default();
        let mut listener = Listener::default();
        let start = Instant::now();
        // 120 beats a minute, below a quiet high tone.
        for n in 0..RATE * 8 {
            let time = n as f32 / RATE as f32;
            let since = time % 0.5;
            let drum = (since * 60.0 * TAU).sin() * (-since * 18.0).exp() * 0.8;
            let tone = (time * 880.0 * TAU).sin() * 0.05;
            let at = start + Duration::from_secs_f32(time);
            listener.hear((drum + tone, drum + tone), RATE, &watch, || at);
        }
        let seen = watch.seen();
        let times: Vec<f32> = seen
            .beats
            .iter()
            .map(|(at, _)| (*at - start).as_secs_f32())
            .collect();
        assert!((14..=16).contains(&times.len()), "{times:?}");
        for time in times {
            let off = (time + 0.25) % 0.5 - 0.25;
            assert!(off.abs() < 0.04, "{time}");
        }
    }

    #[test]
    fn hands_out_what_is_heard_by_now() {
        let watch = Watch::default();
        let loud = |bass| Levels {
            bass,
            ..Default::default()
        };
        let now = Instant::now();
        watch.put(now, loud(0.3), [0.5; PART], None);
        watch.put(now, loud(0.2), [-1.0; PART], Some(0.9));
        watch.put(
            now + Duration::from_secs(60),
            loud(1.0),
            [1.0; PART],
            Some(1.0),
        );
        assert_eq!(watch.levels(), Some(loud(0.3)));
        assert_eq!(watch.levels(), None);
        let wave = watch.wave();
        assert_eq!((wave[0], wave[PART], wave[2 * PART]), (0.5, -1.0, 0.0));
        assert_eq!((watch.beat(), watch.beat()), (Some(0.9), None));
        watch.set_place((0.25, -1.0));
        assert_eq!(watch.place(), (0.25, -1.0));
    }
}
