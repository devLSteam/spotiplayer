//! How one song goes over into the next in a list that is mixed: [`choose`]
//! picks a [`Plan`], and [`Mixer`] carries it out while the next song is
//! decoded. The end of the old song waits in the buffer all the time, so
//! only the start of the new one has to be held back to look at both.

use std::collections::{HashMap, VecDeque};
use std::f32::consts::{FRAC_PI_2, TAU};

use serde::{Deserialize, Serialize};

use crate::beats::{Beats, Grid};
use crate::stretch::{Frame, Stretch};

/// Tempos further apart are not matched.
const CLOSE: f64 = 0.08;
/// Automatic ones are no longer than this, chosen ones than that.
const USUAL_SECONDS: f32 = 16.0;
const MOST_SECONDS: f32 = 24.0;
const FADE_SECONDS: f32 = 5.0;
/// So much silence is left out at the end and at the start.
const MOST_SILENCE: f32 = 6.0;
/// To load the next song and look at it.
const LEAD_SECONDS: f32 = 4.0;
/// Below this the mix is about to be heard.
const NOW_SECONDS: f64 = 0.15;
/// Changes of tempo up to this also change the pitch, as nobody hears that
/// and the beats stay as crisp as they are.
const UNHEARD: f64 = 0.01;
/// Pieces of [`Stretch`] begin up to 14 ms late, half of that on average.
const PIECE_OFF: f64 = 0.007;
/// Where bass ends.
const BASS: f32 = 180.0;
/// How much is mixed at once while the output waits for the buffer.
pub const BLOCK: usize = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// By tempo and key.
    #[default]
    Auto,
    Fade,
    /// The next song rises out of its treble.
    Rise,
    /// The old song ends in echoes.
    Echo,
    Cut,
    /// As the songs are.
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transition {
    pub kind: Kind,
    /// 0 for a length that fits.
    pub bars: u32,
}

/// What is known about a song.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    /// 0 if nobody knows.
    pub bpm: f32,
    /// Such as "9A", or empty.
    pub camelot: String,
}

/// A list whose songs are mixed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mix {
    /// The address of the list.
    pub context: String,
    /// By the addresses of both songs. All others are automatic.
    pub chosen: HashMap<String, HashMap<String, Transition>>,
    pub songs: HashMap<String, Song>,
}

impl Mix {
    pub(crate) fn plan(&self, from: &str, to: &str, joined: bool) -> Plan {
        let chosen = self.chosen.get(from).and_then(|next| next.get(to));
        let song = |uri| self.songs.get(uri).cloned().unwrap_or_default();
        let transition = chosen.copied().unwrap_or_default();
        choose(transition, &song(from), &song(to), joined)
    }
}

/// A key as DJs write it, such as "9A".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    number: u32,
    major: bool,
}

impl Key {
    pub fn read(key: &str) -> Option<Self> {
        let (number, major) = match key.strip_suffix('A') {
            Some(number) => (number, false),
            None => (key.strip_suffix('B')?, true),
        };
        let number = number.parse().ok().filter(|n| (1..=12).contains(n))?;
        Some(Self { number, major })
    }

    /// On the wheel of DJs; up to 1 sounds good.
    pub fn distance(self, other: Self) -> u32 {
        let apart = self.number.abs_diff(other.number);
        apart.min(12 - apart) + u32::from(self.major != other.major)
    }
}

fn key_distance(a: &str, b: &str) -> Option<u32> {
    Some(Key::read(a)?.distance(Key::read(b)?))
}

/// Both tempos as they fit together, one of them halved if needed.
fn tempos(a: f32, b: f32) -> Option<(f32, f32)> {
    if a <= 0.0 || b <= 0.0 {
        return None;
    }
    let close = |(a, b): &(f32, f32)| (f64::from(b / a) - 1.0).abs() <= CLOSE;
    [(a, b), (a, b / 2.0), (a / 2.0, b)].into_iter().find(close)
}

/// How much faster one has to be to be as fast as the other, or as half or
/// double of it: 0.05 is 5 %.
pub fn tempo_distance(a: f32, b: f32) -> f32 {
    let apart = [b, b / 2.0, b * 2.0].map(|b| (b / a).ln().abs());
    apart.into_iter().fold(f32::MAX, f32::min)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    /// On the beat, where the bass changes over in the middle.
    Blend,
    Fade,
    Rise,
    Echo,
    Cut,
    Join,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Plan {
    pub style: Style,
    pub bars: u32,
    pub seconds: f32,
    /// 0 where it has to be measured.
    pub bpm: (f32, f32),
}

impl Plan {
    /// No longer than a third of the shorter song.
    pub fn within(mut self, song_ms: u32) -> Self {
        let most = song_ms as f32 / 3000.0;
        while self.seconds > most && self.bars > 1 {
            self.bars /= 2;
            self.seconds /= 2.0;
        }
        if self.seconds > most {
            (self.style, self.seconds) = (Style::Join, 0.0);
        }
        self
    }

    /// How much of the old song has to wait for this.
    pub fn ahead_ms(&self) -> u32 {
        let seconds = match self.style {
            Style::Join => LEAD_SECONDS,
            Style::Cut => LEAD_SECONDS + MOST_SILENCE,
            // Room to begin with a bar.
            _ => self.seconds * 1.15 + LEAD_SECONDS + MOST_SILENCE,
        };
        (seconds * 1000.0) as u32
    }
}

pub(crate) fn choose(transition: Transition, a: &Song, b: &Song, joined: bool) -> Plan {
    let known = a.bpm > 0.0 && b.bpm > 0.0;
    let fits = tempos(a.bpm, b.bpm);
    let style = match transition.kind {
        Kind::Auto if joined => Style::Join,
        // Those that are not known are measured first.
        Kind::Auto if fits.is_some() || !known => Style::Blend,
        Kind::Auto | Kind::Fade => Style::Fade,
        Kind::Rise => Style::Rise,
        Kind::Echo => Style::Echo,
        Kind::Cut => Style::Cut,
        Kind::None => Style::Join,
    };
    let usual = match (style, key_distance(&a.camelot, &b.camelot)) {
        (Style::Blend, Some(0 | 1)) => 8,
        // The melodies do not go together for long.
        (Style::Blend, Some(3..)) => 2,
        (Style::Echo, _) => 2,
        _ => 4,
    };
    let tempo = fits.map_or(a.bpm, |fits| fits.0);
    let bar = if tempo > 0.0 { 240.0 / tempo } else { 2.0 };
    let (mut bars, most) = match transition.bars {
        0 => (usual, USUAL_SECONDS),
        bars => (bars, MOST_SECONDS),
    };
    while bars > 1 && bars as f32 * bar > most {
        bars /= 2;
    }
    let seconds = match style {
        Style::Join => 0.0,
        Style::Cut => 0.01,
        Style::Fade if transition.bars == 0 => FADE_SECONDS,
        _ => bars as f32 * bar,
    };
    Plan {
        style,
        bars,
        seconds,
        bpm: fits.unwrap_or((a.bpm, b.bpm)),
    }
}

/// Turns sound into another rate. Straight lines between the samples are
/// good enough for the few devices that do not take that of the songs.
#[derive(Clone, Default)]
pub struct Convert {
    last: [f32; 2],
    phase: f64,
}

impl Convert {
    pub fn run(&mut self, samples: &[f32], from: u32, to: u32, mut put: impl FnMut(&[f32])) {
        if from == to {
            return put(samples);
        }
        let step = f64::from(from) / f64::from(to);
        for frame in samples.as_chunks::<2>().0 {
            while self.phase < 1.0 {
                let mix = |channel: usize| {
                    let last = self.last[channel];
                    last + (frame[channel] - last) * self.phase as f32
                };
                put(&[mix(0), mix(1)]);
                self.phase += step;
            }
            self.phase -= 1.0;
            self.last = *frame;
        }
    }
}

/// Where the sound begins and ends, from its loudness.
struct Loudness {
    /// Frames in each.
    step: usize,
    frames: usize,
    energy: f32,
    levels: Vec<f32>,
}

impl Loudness {
    fn new(rate: u32) -> Self {
        Self {
            step: rate as usize / 50,
            frames: 0,
            energy: 0.0,
            levels: Vec::new(),
        }
    }

    fn push(&mut self, samples: &[f32]) {
        for [left, right] in samples.as_chunks::<2>().0 {
            self.energy += left * left + right * right;
            self.frames += 1;
            if self.frames == self.step {
                self.frames = 0;
                let energy = std::mem::take(&mut self.energy) / self.step as f32;
                self.levels.push(energy.sqrt());
            }
        }
    }

    fn silence(&self) -> f32 {
        let mut sorted = self.levels.clone();
        sorted.sort_by(f32::total_cmp);
        let loud = sorted.get(sorted.len() * 9 / 10).copied().unwrap_or(0.0);
        (loud * 0.03).max(1e-4)
    }

    /// Frames of silence before the sound, and after it.
    fn around(&self, most: usize) -> (usize, usize) {
        let silence = self.silence();
        let sounds = |level: &f32| *level > silence;
        let Some(first) = self.levels.iter().position(sounds) else {
            return (0, 0);
        };
        let last = self.levels.iter().rposition(sounds).unwrap_or(first);
        // One more, for soft beginnings.
        let before = first.saturating_sub(1) * self.step;
        let after = (self.levels.len() - 1 - last).saturating_sub(1) * self.step;
        (before.min(most), after.min(most))
    }
}

/// Listens to one of the two songs.
pub struct Look {
    beats: Beats,
    loudness: Loudness,
    rate: u32,
    frames: usize,
}

impl Look {
    pub fn new(rate: u32) -> Self {
        Self {
            beats: Beats::fine(),
            loudness: Loudness::new(rate),
            rate,
            frames: 0,
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.beats.push(samples, self.rate);
        self.loudness.push(samples);
        self.frames += samples.len() / 2;
    }
}

/// Keeps bass and the rest apart; both together are the sound as it was.
#[derive(Clone, Copy, Default)]
struct Split([[f32; 2]; 2]);

impl Split {
    fn run(&mut self, sample: f32, channel: usize, smooth: f32, low: f32, high: f32) -> f32 {
        let state = &mut self.0[channel];
        state[0] += (sample - state[0]) * smooth;
        state[1] += (state[0] - state[1]) * smooth;
        state[1] * low + (sample - state[1]) * high
    }
}

/// How loud the bass and the rest of a song are.
type Levels = (f32, f32);

/// A frame of the new song with the levels of the old one.
type Mixed = (Frame, Levels);

struct Run {
    style: Style,
    /// In frames that are heard.
    length: usize,
    done: usize,
    /// Where the bass changes over, and how long that takes.
    swap: (f32, f32),
    ratio: f64,
    glide: usize,
    stretch: Stretch,
    pending: VecDeque<Frame>,
    old: Split,
    new: Split,
}

impl Run {
    /// Of the old and the new song, and where bass ends in the new one.
    fn levels(&self) -> (Levels, Levels, f32) {
        let part = (self.done as f32 / self.length.max(1) as f32).min(1.0);
        let over = |part: f32| {
            let (new, old) = (part.clamp(0.0, 1.0) * FRAC_PI_2).sin_cos();
            (old, new)
        };
        let (old, new) = over(part);
        match self.style {
            Style::Blend | Style::Rise => {
                let (middle, width) = self.swap;
                let (old_bass, new_bass) = over((part - middle) / width + 0.5);
                let bass = match self.style {
                    // Down to where the others are, one octave after the other.
                    Style::Rise => 2500.0 * (BASS / 2500.0).powf((part / middle).min(1.0)),
                    _ => BASS,
                };
                ((old_bass, old), (new_bass, new), bass)
            }
            Style::Echo => {
                let begins = (self.done as f32 / 200.0).min(1.0);
                ((old, old), (begins, begins), BASS)
            }
            _ => ((old, old), (new, new), BASS),
        }
    }

    fn speed(&self) -> f64 {
        let glided = self.done.saturating_sub(self.length) as f64 / self.glide.max(1) as f64;
        self.ratio + (1.0 - self.ratio) * glided.min(1.0)
    }

    fn is_over(&self) -> bool {
        self.done >= self.length + self.glide
    }

    /// The next frames of the new song, as far as there are enough.
    fn next(&mut self, rate: u32, out: &mut Vec<Mixed>) {
        out.clear();
        let speed = self.speed() as f32;
        let unheard = (self.ratio - 1.0).abs() <= UNHEARD;
        self.stretch
            .set(speed, if unheard { speed } else { 1.0 }, true);
        // With less, it would take this for the end.
        let least = rate as usize * 13 / 100 + 64;
        while out.len() < BLOCK && self.pending.len() > least && !self.is_over() {
            let Some(frame) = self.stretch.next(&mut || self.pending.pop_front()) else {
                return;
            };
            let (old, new, bass) = self.levels();
            let frame = if self.done < self.length {
                let smooth = 1.0 - (-TAU * bass / rate as f32).exp();
                (
                    self.new.run(frame.0, 0, smooth, new.0, new.1),
                    self.new.run(frame.1, 1, smooth, new.0, new.1),
                )
            } else {
                frame
            };
            out.push((frame, old));
            self.done += 1;
        }
    }
}

/// Bends only what is close to too loud.
fn soft(sample: f32) -> f32 {
    const KNEE: f32 = 0.85;
    let over = sample.abs() - KNEE;
    if over <= 0.0 {
        return sample;
    }
    (KNEE + (1.0 - KNEE) * (over / (1.0 - KNEE)).tanh()).copysign(sample)
}

/// Where the mix begins and what it does to the time of the new song.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Entry {
    /// What is left out of the new song at its start.
    pub skip_ms: u32,
    /// So much further than usual it is once it has its own tempo again.
    pub shift_ms: i32,
    /// When that is, after its start.
    pub length_ms: u32,
}

/// What to do with the old song: places are counted in frames from its end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cue {
    /// Where the new song begins.
    pub start: usize,
    /// Where the old one is over.
    pub end: usize,
    /// How long each echo is.
    pub echo: Option<usize>,
}

pub struct Mixer {
    plan: Plan,
    pub rate: u32,
    pub convert: Convert,
    /// The start of the new song, until it is clear what to do.
    head: Vec<f32>,
    run: Option<Run>,
}

impl Mixer {
    pub fn new(plan: Plan, rate: u32) -> Self {
        Self {
            plan,
            rate,
            convert: Convert::default(),
            head: Vec::new(),
            run: None,
        }
    }

    /// Takes the new song at the rate of the output.
    pub fn push(&mut self, samples: &[f32]) {
        match &mut self.run {
            Some(run) => {
                let frames = samples.as_chunks::<2>().0;
                run.pending.extend(frames.iter().map(|f| (f[0], f[1])));
            }
            None => self.head.extend_from_slice(samples),
        }
    }

    pub fn is_decided(&self) -> bool {
        self.run.is_some()
    }

    /// Whether it is time to decide with `left` frames of the old song still
    /// to be heard.
    pub fn is_ready(&self, left: usize) -> bool {
        let has = self.head.len() as f32 / 2.0 / self.rate as f32;
        let left = left as f32 / self.rate as f32;
        let needed = match self.plan.style {
            Style::Join => 0.0,
            Style::Cut | Style::Fade => MOST_SILENCE + 1.0,
            _ => MOST_SILENCE + self.plan.seconds.max(8.0),
        };
        let late = left < self.plan.seconds + 1.0;
        let very_late = left < self.plan.seconds / 2.0 + 0.5;
        has > 0.0 && (has >= needed || late && has >= needed / 2.0 || very_late)
    }

    /// Finds out how both go together. `old` is the end of the old song, of
    /// which `left` frames are still to be heard.
    pub fn decide(&mut self, old: &Look, left: usize) -> (Cue, Entry) {
        let mut new = Look::new(self.rate);
        let rate = f64::from(self.rate);
        let analysed = self.plan.style != Style::Join;
        if analysed {
            new.push(&self.head);
        }
        let most = (MOST_SILENCE * self.rate as f32) as usize;
        let (skip, end) = match analysed {
            true => (new.loudness.around(most).0, old.loudness.around(most).1),
            false => (0, 0),
        };
        let end = end.min(left);
        // Seconds in what was looked at of the old song.
        let over = (old.frames - end) as f64 / rate;
        let soonest = (old.frames as f64 - left as f64) / rate + NOW_SECONDS;
        let soonest = soonest.max(0.0);
        let bars = matches!(self.plan.style, Style::Blend | Style::Rise | Style::Echo);
        let fit = match bars {
            true => fit(&self.plan, old, &new, (skip as f64 / rate, soonest, over)),
            false => None,
        };
        let style = match self.plan.style {
            // Both would only stumble over each other.
            Style::Blend if fit.is_none() => Style::Fade,
            style => style,
        };
        let seconds = match (self.plan.style, style) {
            (Style::Blend, Style::Fade) => self.plan.seconds.min(FADE_SECONDS),
            _ => self.plan.seconds,
        };
        let start = match &fit {
            Some(fit) => fit.start,
            None => (over - f64::from(seconds)).max(soonest).min(over),
        };
        let start_back = old.frames - (start * rate).round() as usize;
        let length = start_back.saturating_sub(end);
        let ratio = fit.as_ref().map_or(1.0, |fit| fit.ratio);
        let beat = fit.as_ref().map_or(0.5, |fit| fit.beat);
        let glide = match (ratio - 1.0).abs() > 1e-6 {
            true => (beat * 8.0 * rate) as usize,
            false => 0,
        };
        let part = |seconds: f64| (seconds * rate / length.max(1) as f64) as f32;
        let swap = match (&fit, style) {
            (Some(fit), Style::Blend) => part(fit.middle),
            (Some(_), _) => 0.75,
            _ => 0.7,
        };
        let mut stretch = Stretch::default();
        stretch.set_rate(self.rate);
        let head = std::mem::take(&mut self.head);
        self.run = Some(Run {
            style,
            length,
            done: 0,
            swap: (swap, part(beat).clamp(0.001, 0.3)),
            ratio,
            glide,
            stretch,
            pending: VecDeque::new(),
            old: Split::default(),
            new: Split::default(),
        });
        self.push(head.get(skip * 2..).unwrap_or_default());
        let shift = (ratio - 1.0) * (length as f64 + glide as f64 / 2.0) / rate;
        let entry = Entry {
            skip_ms: (skip as f64 / rate * 1000.0) as u32,
            shift_ms: (shift * 1000.0) as i32,
            length_ms: ((length + glide) as f64 / rate * 1000.0) as u32,
        };
        log::debug!("mix: {:?} as {style:?}, {entry:?}, {fit:?}", self.plan);
        let cue = Cue {
            start: start_back,
            end,
            echo: (style == Style::Echo).then_some((beat * rate) as usize),
        };
        (cue, entry)
    }

    /// The next part of the new song. Empty until there is more of it.
    pub fn next(&mut self, out: &mut Vec<Mixed>) {
        out.clear();
        if let Some(run) = &mut self.run {
            run.next(self.rate, out);
        }
    }

    /// Both together: a frame of the old song and one from [`Self::next`].
    pub fn blend(&mut self, old: Option<Frame>, (new, (low, high)): Mixed) -> Frame {
        let (Some(run), Some(old)) = (&mut self.run, old) else {
            return new;
        };
        let smooth = 1.0 - (-TAU * BASS / self.rate as f32).exp();
        let left = run.old.run(old.0, 0, smooth, low, high);
        let right = run.old.run(old.1, 1, smooth, low, high);
        (soft(left + new.0), soft(right + new.1))
    }

    /// The rest, once the new song goes on alone.
    pub fn finish(&mut self) -> Option<Vec<Frame>> {
        let mut run = self.run.take_if(|run| run.is_over())?;
        run.stretch.set(1.0, 1.0, true);
        let mut rest = run.stretch.finish();
        rest.extend(run.pending);
        Some(rest)
    }
}

/// How the beats of both go together, in seconds.
#[derive(Debug)]
struct Fit {
    /// Where the new song begins in the old one.
    start: f64,
    /// Where the bass changes over, from there.
    middle: f64,
    /// How much faster the new song has to be.
    ratio: f64,
    beat: f64,
}

fn fit(plan: &Plan, old: &Look, new: &Look, (skip, soonest, over): (f64, f64, f64)) -> Option<Fit> {
    let or_heard = |bpm: f32, look: &Look| match bpm > 0.0 {
        true => Some(bpm),
        false => look.beats.bpm(),
    };
    let (a, b) = tempos(or_heard(plan.bpm.0, old)?, or_heard(plan.bpm.1, new)?)?;
    let old: Grid = old.beats.grid(a)?;
    let new: Grid = new.beats.grid(b)?;
    let ratio = new.beat / old.beat;
    if (ratio - 1.0).abs() > CLOSE + 0.005 {
        return None;
    }
    let bar = old.beat * 4.0;
    let mut bars = f64::from(plan.bars);
    while bars * bar > over - soonest {
        bars /= 2.0;
        if bars < 1.0 {
            return None;
        }
    }
    // The first bar of the new song that is heard as a whole.
    let first = (new.first - skip).rem_euclid(new.beat * 4.0) / ratio;
    let late = match (ratio - 1.0).abs() > UNHEARD {
        true => PIECE_OFF,
        false => 0.0,
    };
    let at = |n: f64| old.first + n * bar - first + late;
    let mut n = ((over - bars * bar - at(0.0)) / bar).round();
    while at(n) < soonest {
        n += 1.0;
    }
    let start = at(n);
    if over - start < bar / 2.0 {
        return None;
    }
    let middle = first + ((over - start) / 2.0 / bar).round() * bar;
    Some(Fit {
        start,
        middle: middle.min((over - start) * 0.75),
        ratio,
        beat: old.beat,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(bpm: f32, camelot: &str) -> Song {
        Song {
            bpm,
            camelot: camelot.into(),
        }
    }

    #[test]
    fn knows_the_wheel_of_keys() {
        for (a, b, distance) in [
            ("9A", "9A", Some(0)),
            ("9A", "9B", Some(1)),
            ("12A", "1A", Some(1)),
            ("12B", "2A", Some(3)),
            ("3A", "9A", Some(6)),
            ("", "9A", None),
            ("13A", "9A", None),
            ("9C", "9A", None),
            ("é", "9A", None),
        ] {
            assert_eq!(key_distance(a, b), distance, "{a} {b}");
            assert_eq!(key_distance(b, a), distance, "{b} {a}");
        }
    }

    #[test]
    fn finds_tempos_that_go_together() {
        assert_eq!(tempos(120.0, 126.0), Some((120.0, 126.0)));
        assert_eq!(tempos(87.0, 172.0), Some((87.0, 86.0)));
        assert_eq!(tempos(140.0, 72.0), Some((70.0, 72.0)));
        assert_eq!(tempos(120.0, 95.0), None);
        assert_eq!(tempos(0.0, 95.0), None);
    }

    #[test]
    fn chooses_by_tempo_and_key() {
        let auto = Transition::default();
        let plan = choose(auto, &song(120.0, "9A"), &song(124.0, "8A"), false);
        assert_eq!(
            (plan.style, plan.bars, plan.seconds),
            (Style::Blend, 8, 16.0)
        );
        // Not too long for slow ones.
        let plan = choose(auto, &song(87.0, "9A"), &song(85.0, "9A"), false);
        assert_eq!((plan.style, plan.bars), (Style::Blend, 4));
        let plan = choose(auto, &song(120.0, "9A"), &song(124.0, "3B"), false);
        assert_eq!((plan.style, plan.bars), (Style::Blend, 2));
        let plan = choose(auto, &song(120.0, "9A"), &song(95.0, "9A"), false);
        assert_eq!((plan.style, plan.seconds), (Style::Fade, FADE_SECONDS));
        // An album stays as it is, unless the user wants something else.
        let (a, b) = (song(120.0, "9A"), song(120.0, "9A"));
        assert_eq!(choose(auto, &a, &b, true).style, Style::Join);
        let rise = Transition {
            kind: Kind::Rise,
            bars: 2,
        };
        let plan = choose(rise, &a, &b, true);
        assert_eq!((plan.style, plan.seconds), (Style::Rise, 4.0));
        assert_eq!(plan.within(60_000).seconds, 4.0);
        assert_eq!(plan.within(7000).seconds, 2.0);
        assert_eq!(plan.within(5000).style, Style::Join);
        let unknown = choose(auto, &Song::default(), &b, false);
        assert_eq!(unknown.style, Style::Blend);
    }

    #[test]
    fn leaves_out_silence() {
        let mut loudness = Loudness::new(1000);
        loudness.push(&[0.0; 1000]);
        loudness.push(&[0.4; 4000]);
        loudness.push(&[0.001; 3000]);
        assert_eq!(loudness.around(5000), (480, 1480));
        assert_eq!(loudness.around(300), (300, 300));
        let mut loudness = Loudness::new(1000);
        loudness.push(&[0.0; 1000]);
        assert_eq!(loudness.around(5000), (0, 0));
    }
}
